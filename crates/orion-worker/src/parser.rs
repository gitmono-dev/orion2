use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use async_trait::async_trait;
use orion_contracts::ws::WsMessage;
use orion_contracts::{ErrorEnvelope, ORION_V1_NAMESPACE, ORION_V1_SCHEMA_VERSION};
use tokio::sync::mpsc;

use crate::coordinator::TargetStatusUpdate;
use crate::executor::{
    BuildExecutor, DEFAULT_EXEC_EVENT_CHANNEL_CAPACITY, ExecError, ExecutionEvent,
    ExecutionOutcome, ExecutionRequest,
};
use crate::libra::CancellationToken;

/// Maximum buffered partial-line bytes held inside [`TargetStatusParser`] before discarding an
/// overlong line without allocating unbounded memory.
pub const MAX_PARSER_LINE_BYTES: usize = 16 * 1024;

/// Fault-tolerant linear-time (`O(len(line))`, zero backtracking regex) parser converting Buck2
/// build output and lifecycle boundaries into validated [`TargetStatusUpdate`] /
/// [`WsMessage::TargetStatus`] updates.
///
/// Unrecognized or malformed output lines are ignored safely and never abort builds or panic
/// (`GC-11`); callers preserve raw output verbatim in the log stream.
#[derive(Debug, Clone)]
pub struct TargetStatusParser {
    operation: orion_contracts::TaskOperation,
    initial_targets: Vec<String>,
    target_states: HashMap<String, String>,
    line_buf: String,
    discarding_overlong: bool,
}

impl TargetStatusParser {
    /// Creates a parser tracking the requested `targets` (ignoring any invalid target string
    /// defensively rather than panicking).
    pub fn new(targets: Vec<String>) -> Self {
        let mut deduped = Vec::new();
        let mut seen = HashSet::new();
        for t in targets {
            let trimmed = t.trim();
            if is_valid_target_path(trimmed) && seen.insert(trimmed.to_owned()) {
                deduped.push(trimmed.to_owned());
            }
        }
        Self {
            operation: orion_contracts::TaskOperation::Build,
            initial_targets: deduped,
            target_states: HashMap::new(),
            line_buf: String::new(),
            discarding_overlong: false,
        }
    }

    /// Emits initial `"running"` status updates for all valid requested targets at build start.
    pub fn initial_updates(&mut self) -> Vec<TargetStatusUpdate> {
        let mut out = Vec::with_capacity(self.initial_targets.len());
        for target in &self.initial_targets {
            self.target_states
                .insert(target.clone(), "running".to_owned());
            out.push(build_target_update(
                target,
                "running",
                "buck2",
                self.operation.as_str(),
            ));
        }
        out
    }

    /// Feeds an incremental output chunk (may contain 0, 1, or many newlines) and returns all
    /// parsed [`TargetStatusUpdate`] items in arrival order.
    pub fn parse_chunk(&mut self, chunk: &str) -> Vec<TargetStatusUpdate> {
        let mut updates = Vec::new();
        if chunk.is_empty() {
            return updates;
        }
        let mut rest = chunk;
        while let Some(nl_idx) = rest.find('\n') {
            let seg = &rest[..nl_idx];
            rest = &rest[nl_idx + 1..];

            if self.discarding_overlong {
                self.discarding_overlong = false;
                self.line_buf.clear();
                continue;
            }
            if self.line_buf.len().saturating_add(seg.len()) > MAX_PARSER_LINE_BYTES {
                self.line_buf.clear();
                continue;
            }
            if self.line_buf.is_empty() {
                if let Some(u) = self.parse_line(seg) {
                    updates.push(u);
                }
            } else {
                self.line_buf.push_str(seg);
                let line = std::mem::take(&mut self.line_buf);
                if let Some(u) = self.parse_line(&line) {
                    updates.push(u);
                }
            }
        }

        if !rest.is_empty() && !self.discarding_overlong {
            if self.line_buf.len().saturating_add(rest.len()) > MAX_PARSER_LINE_BYTES {
                self.line_buf.clear();
                self.discarding_overlong = true;
            } else {
                self.line_buf.push_str(rest);
            }
        }
        updates
    }

    /// Parses a single line in strict `O(len(line))` time with zero panics.
    ///
    /// Returns `None` for any unrecognized or malformed line.
    pub fn parse_line(&mut self, raw_line: &str) -> Option<TargetStatusUpdate> {
        let line = raw_line.trim();
        if line.is_empty() || line.len() > MAX_PARSER_LINE_BYTES {
            return None;
        }
        if line.bytes().any(|b| b < 0x20 && b != b'\t') {
            return None;
        }

        // 1. Structured key=value line:
        //    `ORION_TARGET_STATUS target=//pkg:name status=success [category=...] [action=...]`
        if let Some(rest) = line.strip_prefix("ORION_TARGET_STATUS") {
            return self.parse_structured_line(rest);
        }

        // 2. Buck2 build/action progress lines containing a valid `//...` target label.
        let (status, action) = classify_buck2_line_status(line)?;
        let action = if action == "build" {
            self.operation.as_str()
        } else {
            action
        };
        let target_path = extract_first_target_path(line)?;

        if self.target_states.get(&target_path).map(String::as_str) == Some(status) {
            return None;
        }
        self.target_states
            .insert(target_path.clone(), status.to_owned());
        Some(build_target_update(&target_path, status, "buck2", action))
    }

    /// Flushes any trailing buffered partial line and emits terminal `"success"` or `"failed"`
    /// updates for every initially requested target that has not yet reached a terminal state.
    pub fn finalize(&mut self, build_success: bool) -> Vec<TargetStatusUpdate> {
        let mut updates = Vec::new();
        if !self.discarding_overlong && !self.line_buf.is_empty() {
            let tail = std::mem::take(&mut self.line_buf);
            if let Some(u) = self.parse_line(&tail) {
                updates.push(u);
            }
        } else {
            self.line_buf.clear();
            self.discarding_overlong = false;
        }

        let terminal_status = if build_success { "success" } else { "failed" };
        for target in &self.initial_targets {
            let current = self.target_states.get(target).map(String::as_str);
            let needs_update = if build_success {
                !matches!(current, Some("success" | "failed"))
            } else {
                // On a failed build, never allow an earlier non-authoritative or partial success
                // to mask the terminal failure of a requested target.
                current != Some("failed")
            };
            if needs_update {
                self.target_states
                    .insert(target.clone(), terminal_status.to_owned());
                updates.push(build_target_update(
                    target,
                    terminal_status,
                    "buck2",
                    self.operation.as_str(),
                ));
            }
        }
        updates
    }

    fn parse_structured_line(&mut self, rest: &str) -> Option<TargetStatusUpdate> {
        let mut target: Option<String> = None;
        let mut status: Option<&str> = None;
        let mut category = "buck2";
        let mut action = self.operation.as_str();

        for token in rest.split_whitespace() {
            if let Some(val) = token.strip_prefix("target=") {
                target = Some(normalize_target_token(val)?);
            } else if let Some(val) = token.strip_prefix("status=") {
                status = normalize_status(val);
                status?;
            } else if let Some(val) = token.strip_prefix("category=") {
                if !val.is_empty() && val.len() <= 64 {
                    category = val;
                }
            } else if let Some(val) = token.strip_prefix("action=")
                && !val.is_empty()
                && val.len() <= 64
            {
                action = val;
            }
        }

        let target_path = target?;
        let status = status?;
        if self.target_states.get(&target_path).map(String::as_str) == Some(status) {
            return None;
        }
        self.target_states
            .insert(target_path.clone(), status.to_owned());
        Some(build_target_update(&target_path, status, category, action))
    }
}

/// Converts a [`TargetStatusUpdate`] into a validated [`WsMessage::TargetStatus`].
pub fn to_ws_target_status(
    update: &TargetStatusUpdate,
    worker_id: &str,
    task_id: &str,
    attempt_id: &str,
    lease_id: &str,
) -> Result<WsMessage, ErrorEnvelope> {
    let msg = WsMessage::TargetStatus {
        namespace: ORION_V1_NAMESPACE.to_owned(),
        version: ORION_V1_SCHEMA_VERSION,
        worker_id: worker_id.to_owned(),
        task_id: task_id.to_owned(),
        attempt_id: attempt_id.to_owned(),
        lease_id: lease_id.to_owned(),
        target_path: update.target_path.clone(),
        target_package: update.target_package.clone(),
        target_name: update.target_name.clone(),
        target_configuration: update.target_configuration.clone(),
        category: update.category.clone(),
        identifier: update.identifier.clone(),
        action: update.action.clone(),
        status: update.status.clone(),
    };
    msg.validate()?;
    Ok(msg)
}

/// [`BuildExecutor`] decorator that preserves all output chunks verbatim while emitting parsed
/// [`ExecutionEvent::TargetProgress`] events from [`TargetStatusParser`].
pub struct TargetParsingExecutor {
    inner: Arc<dyn BuildExecutor>,
}

impl TargetParsingExecutor {
    pub fn new(inner: Arc<dyn BuildExecutor>) -> Self {
        Self { inner }
    }
}

#[async_trait]
impl BuildExecutor for TargetParsingExecutor {
    async fn reconcile_startup(&self) -> Result<(), ExecError> {
        self.inner.reconcile_startup().await
    }

    async fn execute(
        &self,
        request: ExecutionRequest,
        event_tx: mpsc::Sender<ExecutionEvent>,
        cancel: CancellationToken,
    ) -> Result<ExecutionOutcome, ExecError> {
        let mut parser = TargetStatusParser::new(request.targets.clone());
        parser.operation = request.operation;
        if !request.operation.is_build() {
            let _ = event_tx
                .send(ExecutionEvent::OutputChunk(format!(
                    "buck2 test {}\n",
                    request.targets.join(" ")
                )))
                .await;
        }
        for update in parser.initial_updates() {
            if event_tx
                .send(ExecutionEvent::TargetProgress(update))
                .await
                .is_err()
            {
                break;
            }
        }

        let (inner_tx, mut inner_rx) =
            mpsc::channel::<ExecutionEvent>(DEFAULT_EXEC_EVENT_CHANNEL_CAPACITY);
        let forward_tx = event_tx.clone();
        let parser_task = tokio::spawn(async move {
            let mut downstream_open = true;
            while let Some(ev) = inner_rx.recv().await {
                match ev {
                    ExecutionEvent::OutputChunk(chunk) => {
                        let parsed_updates = parser.parse_chunk(&chunk);
                        send_retaining_until_closed(
                            &forward_tx,
                            &mut downstream_open,
                            ExecutionEvent::OutputChunk(chunk),
                        )
                        .await;
                        for update in parsed_updates {
                            send_retaining_until_closed(
                                &forward_tx,
                                &mut downstream_open,
                                ExecutionEvent::TargetProgress(update),
                            )
                            .await;
                        }
                    }
                    ExecutionEvent::TargetProgress(update) => {
                        send_retaining_until_closed(
                            &forward_tx,
                            &mut downstream_open,
                            ExecutionEvent::TargetProgress(update),
                        )
                        .await;
                    }
                }
            }
            parser
        });

        let result = self.inner.execute(request, inner_tx, cancel).await;
        if let Ok(mut parser) = parser_task.await {
            let build_success = matches!(&result, Ok(out) if out.success);
            let mut downstream_open = true;
            for update in parser.finalize(build_success) {
                send_retaining_until_closed(
                    &event_tx,
                    &mut downstream_open,
                    ExecutionEvent::TargetProgress(update),
                )
                .await;
            }
        }
        result
    }
}

async fn send_retaining_until_closed(
    tx: &mpsc::Sender<ExecutionEvent>,
    downstream_open: &mut bool,
    event: ExecutionEvent,
) {
    if !*downstream_open {
        return;
    }
    if tx.send(event).await.is_err() {
        *downstream_open = false;
    }
}

fn build_target_update(
    target_path: &str,
    status: &str,
    category: &str,
    action: &str,
) -> TargetStatusUpdate {
    let (target_package, target_name) = split_target_package_and_name(target_path);
    TargetStatusUpdate {
        target_path: target_path.to_owned(),
        target_package,
        target_name,
        target_configuration: "default".to_owned(),
        category: category.to_owned(),
        identifier: target_path.to_owned(),
        action: action.to_owned(),
        status: status.to_owned(),
    }
}

fn split_target_package_and_name(target_path: &str) -> (String, String) {
    if let Some((pkg, name)) = target_path.split_once(':') {
        let package = if pkg.is_empty() { "//" } else { pkg };
        let tname = if name.is_empty() { "all" } else { name };
        (package.to_owned(), tname.to_owned())
    } else {
        let stripped = target_path.trim_start_matches("//");
        let name = stripped
            .rsplit('/')
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or("target");
        (target_path.to_owned(), name.to_owned())
    }
}

fn classify_buck2_line_status(line: &str) -> Option<(&'static str, &'static str)> {
    // Linear-time ASCII case-insensitive prefix/token inspection without regex.
    let lower = line.to_ascii_lowercase();
    if lower.contains("action failed")
        || lower.contains("build failed")
        || lower.starts_with("failed ")
        || lower.starts_with("fail ")
        || lower.contains(" failed:")
        || lower.contains("] fail ")
    {
        return Some(("failed", "build"));
    }
    if lower.contains("action succeeded") {
        return Some(("running", "action_succeeded"));
    }
    if lower.contains("build succeeded")
        || lower.starts_with("built ")
        || lower.starts_with("succeeded ")
        || lower.starts_with("pass ")
        || lower.contains("] pass ")
    {
        return Some(("success", "build"));
    }
    if lower.contains("action started")
        || lower.starts_with("building ")
        || lower.starts_with("running ")
        || lower.contains("] running ")
    {
        return Some(("running", "build"));
    }
    if lower.starts_with("queued ") || lower.starts_with("pending ") || lower.contains("] pending ")
    {
        return Some(("pending", "build"));
    }
    None
}

fn extract_first_target_path(line: &str) -> Option<String> {
    for raw_token in line.split_whitespace() {
        if let Some(target) = normalize_target_token(raw_token) {
            return Some(target);
        }
    }
    None
}

fn normalize_target_token(raw_token: &str) -> Option<String> {
    // Strip common trailing/leading punctuation (brackets, parens, commas, quotes).
    let trimmed = raw_token.trim_matches(|c: char| {
        matches!(
            c,
            '(' | ')' | '[' | ']' | '{' | '}' | ',' | ';' | '"' | '\''
        )
    });
    if trimmed.is_empty() {
        return None;
    }

    // Handle optional cell prefix like `root//pkg:name` -> `//pkg:name`.
    let idx = trimmed.find("//")?;
    let cell_prefix = &trimmed[..idx];
    if !cell_prefix.is_empty()
        && !cell_prefix
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return None;
    }
    let candidate = &trimmed[idx..];

    // Strip optional trailing Buck2 configuration suffix like `//pkg:name (cfg#abc)` or trailing `:`.
    let cleaned = candidate.trim_end_matches(':');
    if !is_valid_target_path(cleaned) {
        return None;
    }
    Some(cleaned.to_owned())
}

fn normalize_status(raw: &str) -> Option<&'static str> {
    match raw {
        "pending" => Some("pending"),
        "running" => Some("running"),
        "success" => Some("success"),
        "failed" => Some("failed"),
        _ => None,
    }
}

fn is_valid_target_path(target: &str) -> bool {
    if !target.starts_with("//") || target.len() <= 2 || target.len() > 256 {
        return false;
    }
    if target.contains("..") {
        return false;
    }
    if target
        .bytes()
        .any(|b| b < 0x21 || b == 0x7f || b == b'\\' || b == b'"' || b == b'\'')
    {
        return false;
    }
    // Reject bare URLs like `//example.com/...` that came from `http://` (handled above via
    // cell_prefix check, which rejects `http:` because of `:`).
    true
}

#[cfg(test)]
mod tests {
    use super::{TargetStatusParser, to_ws_target_status};

    #[test]
    fn initial_updates_emit_running_and_pass_ws_validation() {
        let mut parser = TargetStatusParser::new(vec![
            "//smoke:ok".to_owned(),
            "//app/service:server".to_owned(),
            "//smoke:ok".to_owned(), // duplicate ignored
        ]);
        let initial = parser.initial_updates();
        assert_eq!(initial.len(), 2);
        assert_eq!(initial[0].target_path, "//smoke:ok");
        assert_eq!(initial[0].target_package, "//smoke");
        assert_eq!(initial[0].target_name, "ok");
        assert_eq!(initial[0].status, "running");
        assert_eq!(initial[1].target_path, "//app/service:server");
        assert_eq!(initial[1].target_package, "//app/service");
        assert_eq!(initial[1].target_name, "server");

        for update in &initial {
            let msg = to_ws_target_status(update, "worker-1", "task-1", "att-1", "lease-1")
                .expect("initial TargetStatus must pass WsMessage::validate()");
            msg.validate().expect("WsMessage valid");
        }
    }

    #[test]
    fn parses_buck2_action_and_build_lines_into_valid_ws_messages() {
        let mut parser = TargetStatusParser::new(vec!["//smoke:ok".to_owned()]);
        let _ = parser.initial_updates();

        let u1 = parser
            .parse_line("BUILD SUCCEEDED root//smoke:ok (cfg#1234)")
            .expect("should parse succeeded build");
        assert_eq!(u1.target_path, "//smoke:ok");
        assert_eq!(u1.status, "success");
        to_ws_target_status(&u1, "w1", "t1", "a1", "l1").expect("valid ws msg");

        let u2 = parser
            .parse_line("BUILD FAILED //smoke:fail (exit 1)")
            .expect("should parse failed build");
        assert_eq!(u2.target_path, "//smoke:fail");
        assert_eq!(u2.status, "failed");
        to_ws_target_status(&u2, "w1", "t1", "a1", "l1").expect("valid ws msg");

        let u3 = parser
            .parse_line("ORION_TARGET_STATUS target=//lib:core status=pending action=compile")
            .expect("should parse structured line");
        assert_eq!(u3.target_path, "//lib:core");
        assert_eq!(u3.status, "pending");
        assert_eq!(u3.action, "compile");
        to_ws_target_status(&u3, "w1", "t1", "a1", "l1").expect("valid ws msg");
    }

    #[test]
    fn failed_test_overrides_a_partial_pass_without_becoming_a_build() {
        let mut parser = TargetStatusParser::new(vec!["//:suite".to_owned()]);
        parser.operation = orion_contracts::TaskOperation::Test;
        assert_eq!(parser.initial_updates()[0].action, "test");
        let parsed = parser.parse_chunk("PASS //:suite\n");
        assert_eq!(parsed[0].action, "test");
        let final_update = parser.finalize(false);
        assert_eq!(final_update[0].action, "test");
        assert_eq!(final_update[0].status, "failed");
    }

    #[test]
    fn action_success_does_not_mask_failed_build() {
        let mut parser = TargetStatusParser::new(vec!["//smoke:ok".to_owned()]);
        let init = parser.initial_updates();
        assert_eq!(init.len(), 1);
        assert_eq!(init[0].status, "running");

        // An individual action succeeding keeps the target in `running` (deduped) rather than
        // prematurely marking the entire requested target as terminal `success`.
        assert!(
            parser
                .parse_line("Action succeeded: root//smoke:ok (cfg#1234)")
                .is_none()
        );

        // When the overall build subsequently fails without a target-specific failure line,
        // `finalize(false)` MUST report `//smoke:ok` as `failed`!
        let final_updates = parser.finalize(false);
        assert_eq!(final_updates.len(), 1);
        assert_eq!(final_updates[0].target_path, "//smoke:ok");
        assert_eq!(final_updates[0].status, "failed");
        to_ws_target_status(&final_updates[0], "w1", "t1", "a1", "l1").expect("valid ws msg");

        // Even if an explicit `BUILD SUCCEEDED` was seen earlier for a requested target, if the
        // overall build outcome is failure, `finalize(false)` reconciles it to `failed`.
        let mut parser2 = TargetStatusParser::new(vec!["//smoke:ok".to_owned()]);
        let _ = parser2.initial_updates();
        let u = parser2
            .parse_line("BUILD SUCCEEDED //smoke:ok")
            .expect("succeeded");
        assert_eq!(u.status, "success");
        let reconciled = parser2.finalize(false);
        assert_eq!(reconciled.len(), 1);
        assert_eq!(reconciled[0].status, "failed");
    }

    #[test]
    fn ignores_malformed_unrecognized_and_huge_lines_without_panic() {
        let mut parser = TargetStatusParser::new(vec!["//smoke:ok".to_owned()]);
        let garbage = [
            "",
            "   ",
            "Build ID: 1234-5678",
            "warning: unused variable `x` in http://example.com/foo",
            "Action failed: //../escape:bad",
            "Action succeeded: //",
            "ORION_TARGET_STATUS target=//smoke:ok status=invalid_status",
            "Action succeeded: //bad\x00target:ok",
        ];
        for line in garbage {
            assert!(
                parser.parse_line(line).is_none(),
                "garbage line must be ignored safely: {line:?}"
            );
        }

        // Huge line > MAX_PARSER_LINE_BYTES must be discarded cleanly without OOM or panic,
        // and subsequent valid lines must still parse cleanly!
        let huge = format!("{}//smoke:ok\n", "A".repeat(32 * 1024));
        assert!(parser.parse_chunk(&huge).is_empty());
        let after = parser.parse_chunk("BUILD SUCCEEDED //smoke:ok\n");
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].status, "success");
    }

    #[test]
    fn handles_chunk_boundaries_and_finalizes_unresolved_targets() {
        let mut parser =
            TargetStatusParser::new(vec!["//smoke:ok".to_owned(), "//smoke:other".to_owned()]);
        let _ = parser.initial_updates();

        // Split a single Buck2 line across two chunks.
        assert!(parser.parse_chunk("BUILD SUC").is_empty());
        let parsed = parser.parse_chunk("CEEDED //smoke:ok\n");
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].target_path, "//smoke:ok");
        assert_eq!(parsed[0].status, "success");

        // Finalize(true) must NOT re-emit already-success `//smoke:ok`, and MUST mark
        // unresolved `//smoke:other` as `success`!
        let tail = parser.finalize(true);
        assert_eq!(tail.len(), 1);
        assert_eq!(tail[0].target_path, "//smoke:other");
        assert_eq!(tail[0].status, "success");
        to_ws_target_status(&tail[0], "w1", "t1", "a1", "l1").expect("valid ws msg");
    }

    #[test]
    fn rejects_path_traversal_targets_safely() {
        let mut parser = TargetStatusParser::new(vec![
            "//../../etc/passwd".to_owned(),
            "not_a_target".to_owned(),
            "//valid:target".to_owned(),
        ]);
        let initial = parser.initial_updates();
        assert_eq!(initial.len(), 1);
        assert_eq!(initial[0].target_path, "//valid:target");
    }
}

#!/usr/bin/env python3
"""Validate the GitHub Actions workflow against the plan card."""

from __future__ import annotations

import argparse
import os
import re
import sys
from pathlib import Path

REQUIRED_COMMANDS = (
    "cargo fmt --all --check",
    "cargo clippy --workspace --all-targets -- -D warnings",
    "cargo build --workspace --tests",
    "cargo test --workspace",
    "scripts/ci/run-blackbox.sh",
    "scripts/ci/run-integration.sh",
    "scripts/ci/check-evidence.sh",
    "scripts/ci/collect-evidence.sh",
    "python3 scripts/ci/validate-workflow.py .github/workflows/ci.yml",
)

ORION_DB_TARGETS = (
    "migrate",
    "tasks",
    "leases",
    "target_status",
    "images",
    "log_cursor",
    "crash_windows",
    "forward_upgrade",
    "cl_ci_outbox",
    "log_lease",
)

ORION_LOGS_TARGETS = (
    "append",
    "hub",
    "resume",
    "rustfs",
)

ORION_LOGS_OPTIONAL_TARGETS = ("gcs_contract",)

ORION_SERVER_TARGETS = (
    "http",
    "task_list",
    "workers_status",
    "task_retry",
    "mega2_webhook",
    "ci_callback",
    "outbox_redrive",
    "ws",
    "ws_ack",
    "ws_output",
    "sse",
    "targets",
    "janitor",
    "app_state",
    "production_bootstrap",
    "production_healthcheck",
)

ORION_TEST_SUPPORT_TARGETS = ("staging_worker",)

ORION_WORKER_TARGETS = ("coordinator_lifecycle", "fake_buck2_flow", "libra_to_buck2")

PINNED_ACTION = re.compile(
    r"uses:\s+[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+@[0-9a-f]{40}\b"
)
UNPINNED_ACTION = re.compile(
    r"uses:\s+[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+@(?![0-9a-f]{40}\b)\S+"
)
WORKFLOW_TOP_LEVEL_KEYS = frozenset({"name", "on", "permissions", "jobs"})


def fail(message: str) -> None:
    print(message, file=sys.stderr)
    raise SystemExit(1)


def assert_workflow_yaml(text: str) -> None:
    """Reject invalid GitHub Actions YAML. PyYAML is required."""
    for lineno, raw in enumerate(text.splitlines(), 1):
        if not raw.strip() or raw.lstrip().startswith("#"):
            continue
        if raw.startswith("\t"):
            fail(f"workflow must use spaces, not tabs (line {lineno})")
        if raw[0] in " \t":
            continue
        if ":" not in raw:
            fail(f"workflow line {lineno} is not a mapping entry")
        key = raw.split(":", 1)[0]
        if key not in WORKFLOW_TOP_LEVEL_KEYS:
            fail(
                f"workflow line {lineno} has invalid top-level key {key!r}; "
                "job fields such as timeout-minutes must be indented under jobs.<id>"
            )
    try:
        import yaml
    except ImportError:
        fail("PyYAML is required to validate workflow YAML; install pyyaml")
    try:
        loaded = yaml.safe_load(text)
    except yaml.YAMLError as exc:
        fail(f"workflow is not valid YAML: {exc}")
    if not isinstance(loaded, dict):
        fail("workflow YAML must be a mapping")
    # PyYAML 1.1 parses GitHub's `on:` key as boolean True; do not compare keys to
    # WORKFLOW_TOP_LEVEL_KEYS here. The line scan above already rejected stray
    # top-level fields such as unindented timeout-minutes.
    jobs = loaded.get("jobs")
    if not isinstance(jobs, dict) or "pt01" not in jobs:
        fail("workflow YAML must define jobs.pt01")
    job = jobs["pt01"]
    if not isinstance(job, dict):
        fail("jobs.pt01 must be a mapping")
    if "timeout-minutes" in loaded:
        fail("timeout-minutes must not be a top-level workflow key")
    timeout = job.get("timeout-minutes")
    if timeout is not None and not isinstance(timeout, int):
        fail("jobs.pt01.timeout-minutes must be an integer")


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("workflow")
    args = parser.parse_args()
    path = Path(args.workflow)
    if not path.is_file():
        fail(f"missing workflow {path}")
    text = path.read_text(encoding="utf-8")
    assert_workflow_yaml(text)
    if not text.startswith("name: orion2 CI"):
        fail("workflow display name must be orion2 CI")
    if "continue-on-error: true" in text:
        fail("continue-on-error would allow false success")
    if re.search(r"(?i)skip.*(integration|black-box|blackbox)", text):
        fail("workflow must not skip integration or black-box")
    if "1.98.0" not in text and "rust-toolchain.toml" not in text:
        fail("workflow must pin the 1.98.0 toolchain")
    if "RUN_ID" not in text:
        fail("workflow must use export-first RUN_ID")
    if "github.run_id" not in text or "github.run_attempt" not in text:
        fail("remote job must use unique run/attempt ID")
    for command in REQUIRED_COMMANDS:
        if command not in text:
            fail(f"workflow missing required command: {command}")
    if not PINNED_ACTION.search(text):
        fail("workflow actions must be pinned to 40-character SHAs")
    unpinned = UNPINNED_ACTION.findall(text)
    if unpinned:
        fail(f"unpinned actions: {unpinned}")
    if ".env.test.example" not in text:
        fail("CI must create .env.test from the tracked example, not production secrets")

    integration = path.resolve().parents[2] / "scripts" / "ci" / "run-integration.sh"
    if not integration.is_file():
        fail(f"missing {integration}")
    integration_text = integration.read_text(encoding="utf-8")
    if 'mkdir -p "${ARTIFACT}/logs"' not in integration_text:
        fail("run-integration.sh must mkdir the logs directory before orion-db tests")
    if "sanitize.py" not in integration_text:
        fail("run-integration.sh must sanitize orion-db logs")
    if '"${SCRIPTS}/with-run.sh"' not in integration_text:
        fail("run-integration.sh must exercise with-run.sh lifecycle cleanup")
    if "success=2 failure=1 cleanup=3" not in integration_text:
        fail("run-integration.sh must cover consecutive success and failure cleanup")
    for name in ORION_DB_TARGETS:
        needle = f"cargo test -p orion-db --test {name}"
        helper = f"run_orion_db_test {name}"
        if needle not in integration_text and helper not in integration_text:
            fail(f"run-integration.sh must run cargo test -p orion-db --test {name}")
    for name in ORION_LOGS_TARGETS:
        needle = f"cargo test -p orion-logs --test {name}"
        helper = f"run_orion_logs_test {name}"
        if needle not in integration_text and helper not in integration_text:
            fail(f"run-integration.sh must run cargo test -p orion-logs --test {name}")
    gcs_selector = path.resolve().parents[2] / "scripts" / "ci" / "gcs-target-enabled.sh"
    if not gcs_selector.is_file():
        fail(f"missing {gcs_selector}")
    if not os.access(gcs_selector, os.X_OK):
        fail(f"{gcs_selector} must be executable")
    active_lines = [
        line.strip()
        for line in integration_text.splitlines()
        if line.strip() and not line.lstrip().startswith("#")
    ]
    active_script = "\n".join(active_lines)
    for name in ORION_LOGS_OPTIONAL_TARGETS:
        guarded = re.compile(
            r'(?m)^if\s+"?\$\{ROOT\}/scripts/ci/gcs-target-enabled\.sh"?;\s*then\n'
            rf'(?:(?!fi\b|else\b|elif\b).*\n)*?(?:run_orion_logs_test\s+{re.escape(name)}|cargo\s+test\s+-p\s+orion-logs\s+--test\s+{re.escape(name)}(?:\s+--(?:\s+(?:--ignored|--nocapture|--test-threads=[0-9]+))+)?)\n'
            r'(?:(?!fi\b|else\b|elif\b).*\n)*?fi$'
        )
        matches = list(guarded.finditer(active_script))
        if not matches:
            fail(
                f"run-integration.sh must guard cargo test -p orion-logs --test {name} "
                "inside an active if scripts/ci/gcs-target-enabled.sh block"
            )
        outside_guard = guarded.sub("", active_script)
        if re.search(rf"\b{re.escape(name)}\b", outside_guard):
            fail(
                f"run-integration.sh must not invoke {name} outside the "
                "scripts/ci/gcs-target-enabled.sh conditional guard"
            )
    for name in ORION_SERVER_TARGETS:
        needle = f"cargo test -p orion-server --test {name}"
        helper = f"run_orion_server_test {name}"
        if needle not in integration_text and helper not in integration_text:
            fail(f"run-integration.sh must run cargo test -p orion-server --test {name}")
    for name in ORION_TEST_SUPPORT_TARGETS:
        needle = f"cargo test -p orion-test-support --test {name}"
        helper = f"run_orion_support_test {name}"
        if needle not in integration_text and helper not in integration_text:
            fail(f"run-integration.sh must run cargo test -p orion-test-support --test {name}")
    for name in ORION_WORKER_TARGETS:
        needle = f"cargo test -p orion-worker --test {name}"
        helper = f"run_orion_worker_test {name}"
        if needle not in integration_text and helper not in integration_text:
            fail(f"run-integration.sh must run cargo test -p orion-worker --test {name}")
    if 'ORION_SERVER_BIN="${ROOT}/target/debug/orion-server"' not in integration_text:
        fail("staging_worker must use an explicit server binary")
    print("workflow ok")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

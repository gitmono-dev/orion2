"""Validate completed local operations against synthetic build records."""

from __future__ import annotations

import re

from local_operations_run_selection import (
    MAX_OPERATION_ID,
    MAX_SNAPSHOT_POLLS,
    SelectionError,
    select_operation_id,
)


_SHA_PATTERN = re.compile(r"^[0-9a-f]{40}$")
_OPERATION_KEYS = {
    "operation_id",
    "origin",
    "display_title",
    "state",
    "conclusion",
    "source_sha",
    "head_sha",
}
_INSTALLED_RECORD_KEYS = {"source_sha", "head_sha"}
_STATES = {"queued", "running", "completed"}
_CONCLUSIONS = {"success", "failure", "cancelled"}


def _validate_sha(value: object, reason: str) -> str:
    if not isinstance(value, str) or not _SHA_PATTERN.fullmatch(value):
        raise SelectionError(reason)
    return value


def _resolve_expected_identity(
    source_context: dict[str, str],
    release_head_sha: str | None,
    installed_record: dict[str, str] | None,
) -> tuple[str, str]:
    if type(source_context) is not dict:
        raise SelectionError("source-context")

    mode = source_context.get("mode")
    if mode == "environment":
        if set(source_context) != {"mode", "OPERATIONS_SOURCE_SHA"}:
            raise SelectionError("environment-source")
        source_sha = _validate_sha(
            source_context.get("OPERATIONS_SOURCE_SHA"), "environment-source"
        )
        if release_head_sha is None:
            raise SelectionError("release-head")
        expected_head = _validate_sha(release_head_sha, "release-head")
        if installed_record is not None:
            raise SelectionError("record-mode")
        return source_sha, expected_head

    if mode == "installed-record":
        if set(source_context) != {"mode", "final_source_sha"}:
            raise SelectionError("source-context")
        source_sha = _validate_sha(
            source_context.get("final_source_sha"), "final-source"
        )
        if release_head_sha is not None:
            raise SelectionError("record-mode")
        if type(installed_record) is not dict or set(installed_record) != _INSTALLED_RECORD_KEYS:
            raise SelectionError("installed-record")
        record_source = _validate_sha(
            installed_record.get("source_sha"), "record-source"
        )
        expected_head = _validate_sha(installed_record.get("head_sha"), "record-head")
        if record_source != source_sha:
            raise SelectionError("record-source")
        return source_sha, expected_head

    raise SelectionError("source-context")


def _validate_operation(record: object) -> dict[str, object]:
    if type(record) is not dict or set(record) != _OPERATION_KEYS:
        raise SelectionError("record")

    operation_id = record["operation_id"]
    if (
        type(operation_id) is not int
        or operation_id <= 0
        or operation_id > MAX_OPERATION_ID
    ):
        raise SelectionError("operation-id")
    if not isinstance(record["origin"], str) or not isinstance(
        record["display_title"], str
    ):
        raise SelectionError("record")
    if not isinstance(record["state"], str) or record["state"] not in _STATES:
        raise SelectionError("state")
    conclusion = record["conclusion"]
    if conclusion is not None and (
        not isinstance(conclusion, str)
        or conclusion not in {"", *_CONCLUSIONS}
    ):
        raise SelectionError("conclusion")
    _validate_sha(record["source_sha"], "operation-source")
    _validate_sha(record["head_sha"], "operation-head")
    return record


def select_completed_success(
    snapshots: list[list[dict[str, object]]],
    *,
    source_context: dict[str, str],
    release_head_sha: str | None = None,
    installed_record: dict[str, str] | None = None,
) -> int:
    """Return a unique completed-success local operation from memory snapshots.

    ``source_context`` models resolver inputs only; it never reads the process
    environment or an installed file. The scan and every record are bounded by
    the caller-provided fixture data. No I/O, sleep, or network is performed.
    """
    if type(snapshots) is not list:
        raise SelectionError("snapshots")

    source_sha, expected_head = _resolve_expected_identity(
        source_context, release_head_sha, installed_record
    )
    observed_records = False
    for snapshot in snapshots[:MAX_SNAPSHOT_POLLS]:
        if type(snapshot) is not list:
            raise SelectionError("snapshot")
        if snapshot:
            observed_records = True

        validated = [_validate_operation(record) for record in snapshot]
        selection_snapshot = [
            {
                "operation_id": record["operation_id"],
                "origin": record["origin"],
                "display_title": record["display_title"],
            }
            for record in validated
        ]
        try:
            operation_id = select_operation_id(
                [selection_snapshot], "final", source_sha, expected_head
            )
        except SelectionError as error:
            if error.reason in {"empty", "timeout"}:
                continue
            raise

        selected = next(
            record for record in validated if record["operation_id"] == operation_id
        )
        if selected["source_sha"] != source_sha:
            raise SelectionError("operation-source")
        if selected["head_sha"] != expected_head:
            raise SelectionError("operation-head")
        if selected["state"] != "completed":
            raise SelectionError("status")
        if selected["conclusion"] != "success":
            raise SelectionError("conclusion")
        return operation_id

    if not observed_records:
        raise SelectionError("empty")
    raise SelectionError("timeout")

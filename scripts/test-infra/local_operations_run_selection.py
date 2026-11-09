"""Select a unique operation from bounded, in-memory local build snapshots."""

from __future__ import annotations

import re


MAX_OPERATION_ID = 9_223_372_036_854_775_807
MAX_SNAPSHOT_POLLS = 24
_SOURCE_PATTERN = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._/-]{0,127}$")
_HEAD_PATTERN = re.compile(r"^[0-9a-f]{40}$")
_TITLE_PATTERN = re.compile(
    r"^orion2-local-operation mode=(component|final) "
    r"source=([A-Za-z0-9][A-Za-z0-9._/-]{0,127}) head=([0-9a-f]{40})$"
)
_RECORD_KEYS = {"operation_id", "origin", "display_title"}


class SelectionError(Exception):
    """A stable failure reason for a local operation selection fixture."""

    def __init__(self, reason: str) -> None:
        super().__init__(reason)
        self.reason = reason


def _validate_query(mode: str, source: str, head: str) -> None:
    if not isinstance(mode, str) or mode not in {"component", "final"}:
        raise SelectionError("query")
    if not isinstance(source, str) or not _SOURCE_PATTERN.fullmatch(source):
        raise SelectionError("query")
    if not isinstance(head, str) or not _HEAD_PATTERN.fullmatch(head):
        raise SelectionError("query")


def _validate_record(record: object) -> dict[str, object]:
    if type(record) is not dict or set(record) != _RECORD_KEYS:
        raise SelectionError("record")
    if not isinstance(record["origin"], str) or not isinstance(
        record["display_title"], str
    ):
        raise SelectionError("record")
    return record


def select_operation_id(
    snapshots: list[list[dict[str, object]]], mode: str, source: str, head: str
) -> int:
    """Return the unique matching local operation ID from bounded snapshots.

    Snapshots are supplied by the caller, so this helper performs no I/O and
    never sleeps. Empty snapshots may precede the snapshot containing the
    record. The scan is capped to keep the simulated wait bounded.
    """
    _validate_query(mode, source, head)
    if type(snapshots) is not list:
        raise SelectionError("snapshots")

    observed_records = False
    for snapshot in snapshots[:MAX_SNAPSHOT_POLLS]:
        if type(snapshot) is not list:
            raise SelectionError("snapshot")
        if snapshot:
            observed_records = True

        matches: list[int] = []
        for raw_record in snapshot:
            record = _validate_record(raw_record)
            if record["origin"] != "local-build":
                continue

            title = record["display_title"]
            match = _TITLE_PATTERN.fullmatch(title)
            if match is None:
                raise SelectionError("title")
            record_mode, record_source, record_head = match.groups()
            if (record_mode, record_source, record_head) != (mode, source, head):
                continue

            operation_id = record["operation_id"]
            if (
                type(operation_id) is not int
                or operation_id <= 0
                or operation_id > MAX_OPERATION_ID
            ):
                raise SelectionError("operation-id")
            matches.append(operation_id)

        if len(matches) > 1:
            raise SelectionError("multiple")
        if matches:
            return matches[0]

    if not observed_records:
        raise SelectionError("empty")
    raise SelectionError("timeout")

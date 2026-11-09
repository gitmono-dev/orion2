"""Wait for local operation states in bounded, in-memory snapshots."""

from __future__ import annotations

from local_operations_run_selection import (
    MAX_SNAPSHOT_POLLS,
    SelectionError,
    select_operation_id,
)


_ALLOWED_STATES = {"queued", "running", "completed"}
_RECORD_KEYS = {"operation_id", "origin", "display_title", "state"}


def wait_for_operation_id(
    snapshots: list[list[dict[str, object]]],
    target_state: str,
    mode: str,
    source: str,
    head: str,
) -> int:
    """Return the unique operation observed in the exact requested state.

    Snapshots are supplied in memory and capped at the same bound as the
    PRD-73 local selector. No clock, sleep, filesystem or network is used.
    """
    if not isinstance(target_state, str) or target_state not in {"queued", "running"}:
        raise SelectionError("state")
    if type(snapshots) is not list:
        raise SelectionError("snapshots")
    try:
        select_operation_id([], mode, source, head)
    except SelectionError as error:
        if error.reason != "empty":
            raise

    observed_records = False
    for snapshot in snapshots[:MAX_SNAPSHOT_POLLS]:
        if type(snapshot) is not list:
            raise SelectionError("snapshot")
        if snapshot:
            observed_records = True

        eligible: list[dict[str, object]] = []
        for record in snapshot:
            if type(record) is not dict or set(record) != _RECORD_KEYS:
                raise SelectionError("record")
            state = record["state"]
            if not isinstance(state, str) or state not in _ALLOWED_STATES:
                raise SelectionError("state")
            if state == target_state:
                eligible.append(
                    {
                        "operation_id": record["operation_id"],
                        "origin": record["origin"],
                        "display_title": record["display_title"],
                    }
                )

        try:
            return select_operation_id([eligible], mode, source, head)
        except SelectionError as error:
            if error.reason not in {"empty", "timeout"}:
                raise

    if not observed_records:
        raise SelectionError("empty")
    raise SelectionError("timeout")

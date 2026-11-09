"""Validate completed local operations against synthetic build records."""

from __future__ import annotations

import hashlib
import os
import re
import stat
from pathlib import Path
from types import ModuleType


class ModuleRootError(Exception):
    """A stable failure reason for local sibling-module resolution."""

    def __init__(self, reason: str) -> None:
        super().__init__(reason)
        self.reason = reason


def _canonical_regular_file(path: Path, reason: str) -> tuple[Path, os.stat_result]:
    try:
        info = path.lstat()
        canonical = path.resolve(strict=True)
    except OSError as error:
        raise ModuleRootError(reason) from error
    if stat.S_ISLNK(info.st_mode) or not stat.S_ISREG(info.st_mode) or canonical != path:
        raise ModuleRootError(reason)
    return canonical, info


def load_selection_helper(
    script_file: str | Path,
) -> tuple[ModuleType, Path, str]:
    """Load the regular selector sibling from this fixture's canonical root.

    The module source is read once from an O_NOFOLLOW descriptor, hashed, and
    executed from those same bytes so caller CWD and same-named modules cannot
    change the code being loaded.
    """
    script_path = Path(os.path.abspath(script_file))
    canonical_script, _ = _canonical_regular_file(script_path, "entrypoint")
    root = canonical_script.parent
    helper_path = root / "local_operations_run_selection.py"
    canonical_helper, path_info = _canonical_regular_file(helper_path, "selector")
    if canonical_helper.parent != root:
        raise ModuleRootError("selector-root")
    if not hasattr(os, "O_NOFOLLOW"):
        raise ModuleRootError("platform")

    flags = os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW | os.O_NONBLOCK
    try:
        descriptor = os.open(canonical_helper, flags)
    except OSError as error:
        raise ModuleRootError("selector") from error

    try:
        before = os.fstat(descriptor)
        if (
            not stat.S_ISREG(before.st_mode)
            or (before.st_dev, before.st_ino) != (path_info.st_dev, path_info.st_ino)
        ):
            raise ModuleRootError("selector-changed")

        source = bytearray()
        while chunk := os.read(descriptor, 65_536):
            source.extend(chunk)
            if len(source) > 1_048_576:
                raise ModuleRootError("selector-size")
        after = os.fstat(descriptor)
        current = canonical_helper.lstat()
        identity_before = (
            before.st_dev,
            before.st_ino,
            before.st_size,
            before.st_mtime_ns,
            before.st_ctime_ns,
        )
        identity_after = (
            after.st_dev,
            after.st_ino,
            after.st_size,
            after.st_mtime_ns,
            after.st_ctime_ns,
        )
        identity_path = (current.st_dev, current.st_ino)
        if (
            identity_before != identity_after
            or identity_path != identity_before[:2]
            or after.st_size != len(source)
        ):
            raise ModuleRootError("selector-changed")
    except OSError as error:
        raise ModuleRootError("selector") from error
    finally:
        os.close(descriptor)

    source_bytes = bytes(source)
    source_sha256 = hashlib.sha256(source_bytes).hexdigest()
    module = ModuleType("_orion2_local_operations_run_selection")
    module.__file__ = str(canonical_helper)
    try:
        code = compile(source_bytes, str(canonical_helper), "exec")
        exec(code, module.__dict__)
    except (SyntaxError, OSError) as error:
        raise ModuleRootError("selector-load") from error
    return module, canonical_helper, source_sha256


_SELECTION_MODULE, SELECTION_HELPER_PATH, SELECTION_HELPER_SHA256 = (
    load_selection_helper(__file__)
)
MAX_OPERATION_ID = _SELECTION_MODULE.MAX_OPERATION_ID
MAX_SNAPSHOT_POLLS = _SELECTION_MODULE.MAX_SNAPSHOT_POLLS
SelectionError = _SELECTION_MODULE.SelectionError
select_operation_id = _SELECTION_MODULE.select_operation_id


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

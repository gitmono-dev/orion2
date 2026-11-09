#!/usr/bin/env python3
"""In-memory fixture for a local backup freeze fence and source watermark."""

from __future__ import annotations

from dataclasses import dataclass, field
import hashlib
import json
import math
import re
import shutil
import stat
import threading
import time
from pathlib import Path


RUN_ID_RE = re.compile(r"^[a-z0-9][a-z0-9-]{0,48}$")
ATTEMPT_ID_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$")
BACKUP_ID_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$")
BACKUP_FAILURE_REASON = "backup-failed"


class BackupFreezeError(ValueError):
    """Raised when the local freeze fixture violates its state contract."""


@dataclass(frozen=True, slots=True)
class Operation:
    run_id: str
    kind: str
    attempt_id: str | None
    ordinal: int
    _owner: object = field(repr=False, compare=False)


@dataclass(frozen=True, slots=True)
class FreezeSnapshot:
    run_id: str
    db_watermark: int
    attempt_sequences: tuple[tuple[str, int], ...]
    logical_payload_bytes: int


@dataclass(frozen=True, slots=True)
class FreezeStatus:
    phase: str
    accepting_writes: bool
    accepting_janitor: bool
    listener_open: bool
    writer_pool_open: bool
    in_flight_writes: int
    in_flight_janitor: int


@dataclass(frozen=True, slots=True)
class BackupFailureAlert:
    run_id: str
    backup_id: str
    reason_code: str


class LocalBackupFreeze:
    """Model only the local admission, drain, and immutable snapshot boundary."""

    def __init__(self, run_id: str) -> None:
        if not isinstance(run_id, str) or not RUN_ID_RE.fullmatch(run_id):
            raise BackupFreezeError("invalid-run-id")
        self.run_id = run_id
        self._condition = threading.Condition()
        self._owner = object()
        self._next_ordinal = 0
        self._active: dict[int, Operation] = {}
        self._phase = "open"
        self._accepting_writes = True
        self._accepting_janitor = True
        self._listener_open = True
        self._writer_pool_open = True
        self._db_watermark = 0
        self._attempt_sequences: dict[str, int] = {}
        self._snapshot: FreezeSnapshot | None = None
        self._failure_alerts: list[BackupFailureAlert] = []

    def _begin(self, kind: str, attempt_id: str | None = None) -> Operation:
        with self._condition:
            accepting_phase = self._phase in {"open", "complete", "recovered-after-failure"}
            if kind == "write":
                allowed = (
                    accepting_phase
                    and self._accepting_writes
                    and self._listener_open
                )
                if not allowed or not self._writer_pool_open:
                    raise BackupFreezeError("writes-frozen")
            elif not accepting_phase or not self._accepting_janitor:
                raise BackupFreezeError("janitor-frozen")

            self._next_ordinal += 1
            operation = Operation(self.run_id, kind, attempt_id, self._next_ordinal, self._owner)
            self._active[operation.ordinal] = operation
            return operation

    def begin_write(self, attempt_id: str) -> Operation:
        if not isinstance(attempt_id, str) or not ATTEMPT_ID_RE.fullmatch(attempt_id):
            raise BackupFreezeError("invalid-attempt-id")
        return self._begin("write", attempt_id)

    def begin_janitor_operation(self) -> Operation:
        return self._begin("janitor")

    def _take(self, operation: Operation, expected_kind: str | None = None) -> Operation:
        if operation.run_id != self.run_id:
            raise BackupFreezeError("run-id-mismatch")
        if operation._owner is not self._owner:
            raise BackupFreezeError("foreign-operation")
        active = self._active.get(operation.ordinal)
        if active is not operation:
            raise BackupFreezeError("operation-not-active")
        if expected_kind is not None and operation.kind != expected_kind:
            raise BackupFreezeError("operation-kind-mismatch")
        del self._active[operation.ordinal]
        return operation

    def commit_write(self, operation: Operation) -> int:
        with self._condition:
            if operation.attempt_id is None:
                raise BackupFreezeError("write-operation-missing-attempt")
            current = self._take(operation, "write")
            self._db_watermark += 1
            self._attempt_sequences[current.attempt_id] = self._attempt_sequences.get(current.attempt_id, 0) + 1
            self._condition.notify_all()
            return self._db_watermark

    def finish_janitor_operation(self, operation: Operation) -> None:
        with self._condition:
            self._take(operation, "janitor")
            self._condition.notify_all()

    def abandon(self, operation: Operation) -> None:
        """Release an uncommitted synthetic operation without advancing watermarks."""

        with self._condition:
            self._take(operation)
            self._condition.notify_all()

    def status(self) -> FreezeStatus:
        with self._condition:
            writes = sum(item.kind == "write" for item in self._active.values())
            janitor = len(self._active) - writes
            return FreezeStatus(
                self._phase,
                self._accepting_writes,
                self._accepting_janitor,
                self._listener_open,
                self._writer_pool_open,
                writes,
                janitor,
            )

    def wait_for_phase(self, phase: str, timeout_seconds: float) -> bool:
        with self._condition:
            return self._condition.wait_for(lambda: self._phase == phase, timeout_seconds)

    def read_snapshot(self, run_id: str) -> FreezeSnapshot:
        with self._condition:
            if run_id != self.run_id:
                raise BackupFreezeError("run-id-mismatch")
            if self._snapshot is None:
                raise BackupFreezeError("snapshot-not-ready")
            return self._snapshot

    @property
    def failure_alerts(self) -> tuple[BackupFailureAlert, ...]:
        with self._condition:
            return tuple(self._failure_alerts)

    def validate_snapshot(self, snapshot: FreezeSnapshot) -> None:
        with self._condition:
            if not isinstance(snapshot, FreezeSnapshot) or snapshot.run_id != self.run_id:
                raise BackupFreezeError("run-id-mismatch")
            if self._snapshot is not snapshot:
                raise BackupFreezeError("foreign-snapshot")
            if self._phase != "frozen":
                raise BackupFreezeError("snapshot-not-frozen")

    def unfreeze_after_success(self, snapshot: FreezeSnapshot, complete_directory: Path) -> None:
        """Reopen the fixture only when a complete marker binds this frozen cut."""

        self.validate_snapshot(snapshot)
        backup = Path(complete_directory)
        try:
            directory_info = backup.lstat()
            canonical = backup.resolve(strict=True)
            marker = backup / ".complete"
            manifest_path = backup / "manifest.json"
            marker_info = marker.lstat()
            manifest_info = manifest_path.lstat()
            if (
                not backup.is_absolute()
                or backup.is_symlink()
                or not stat.S_ISDIR(directory_info.st_mode)
                or canonical != backup
                or backup.parent.name != "backup-repository"
                or backup.parent.parent.name != self.run_id
                or marker.is_symlink()
                or manifest_path.is_symlink()
                or not stat.S_ISREG(marker_info.st_mode)
                or not stat.S_ISREG(manifest_info.st_mode)
                or manifest_info.st_size > 1024 * 1024
            ):
                raise OSError("invalid complete backup path")
            manifest_bytes = manifest_path.read_bytes()
            expected_marker = hashlib.sha256(manifest_bytes).hexdigest().encode("ascii") + b"\n"
            if marker.read_bytes() != expected_marker:
                raise OSError("complete marker mismatch")
            manifest = json.loads(manifest_bytes)
            if (
                not isinstance(manifest, dict)
                or manifest.get("schema") != "orion2.backup-fixture.v1"
                or manifest.get("run_id") != self.run_id
                or manifest.get("backup_id") != backup.name
                or manifest.get("source_watermark") != snapshot.db_watermark
            ):
                raise OSError("snapshot binding mismatch")
            from local_backup_repository import list_complete_backups

            verified = list_complete_backups(backup.parent, self.run_id)
            if not any(item["path"] == backup for item in verified):
                raise OSError("backup members are not verified")
        except (OSError, ValueError, TypeError) as error:
            raise BackupFreezeError("complete-backup-not-verified") from error

        with self._condition:
            if self._phase != "frozen" or self._snapshot is not snapshot:
                raise BackupFreezeError("snapshot-not-frozen")
            self._phase = "complete"
            self._accepting_writes = True
            self._accepting_janitor = True
            self._listener_open = True
            self._writer_pool_open = True
            self._condition.notify_all()

    def recover_after_failure(
        self,
        snapshot: FreezeSnapshot,
        repository: Path,
        backup_id: str,
        reason_code: str = BACKUP_FAILURE_REASON,
    ) -> BackupFailureAlert:
        """Remove only this RUN_ID's failed attempt, then reopen local admission."""

        self.validate_snapshot(snapshot)
        if not isinstance(backup_id, str) or not BACKUP_ID_RE.fullmatch(backup_id):
            raise BackupFreezeError("invalid-backup-id")
        if reason_code != BACKUP_FAILURE_REASON:
            raise BackupFreezeError("invalid-backup-failure-reason")

        root = Path(repository)
        try:
            root_info = root.lstat()
            canonical_root = root.resolve(strict=True)
            run_root = root.parent
            run_info = run_root.lstat()
            canonical_run_root = run_root.resolve(strict=True)
            if (
                not root.is_absolute()
                or root.is_symlink()
                or not stat.S_ISDIR(root_info.st_mode)
                or canonical_root != root
                or root.name != "backup-repository"
                or run_root.name != self.run_id
                or run_root.is_symlink()
                or not stat.S_ISDIR(run_info.st_mode)
                or canonical_run_root != run_root
            ):
                raise OSError("invalid backup repository")

            partial = root / backup_id
            try:
                partial_info = partial.lstat()
            except FileNotFoundError:
                partial_info = None
            if partial_info is not None:
                canonical_partial = partial.resolve(strict=True)
                if (
                    partial.is_symlink()
                    or not stat.S_ISDIR(partial_info.st_mode)
                    or canonical_partial != partial
                    or canonical_partial.parent != canonical_root
                ):
                    raise OSError("invalid partial backup")
                shutil.rmtree(partial)
            if partial.exists() or partial.is_symlink():
                raise OSError("partial backup remains")
        except OSError as error:
            raise BackupFreezeError("partial-backup-cleanup-failed") from error

        alert = BackupFailureAlert(self.run_id, backup_id, BACKUP_FAILURE_REASON)
        with self._condition:
            if self._phase != "frozen" or self._snapshot is not snapshot:
                raise BackupFreezeError("snapshot-not-frozen")
            if self._active:
                raise BackupFreezeError("operations-active-during-recovery")
            self._phase = "recovered-after-failure"
            self._accepting_writes = True
            self._accepting_janitor = True
            self._listener_open = True
            self._writer_pool_open = True
            self._failure_alerts.append(alert)
            self._condition.notify_all()
        return alert

    def freeze(self, logical_payload_bytes: int, timeout_seconds: float = 900.0) -> FreezeSnapshot:
        if (
            not isinstance(logical_payload_bytes, int)
            or isinstance(logical_payload_bytes, bool)
            or logical_payload_bytes < 0
        ):
            raise BackupFreezeError("invalid-logical-payload-size")
        if not isinstance(timeout_seconds, (int, float)) or isinstance(timeout_seconds, bool):
            raise BackupFreezeError("invalid-freeze-timeout")
        try:
            timeout = float(timeout_seconds)
        except OverflowError as error:
            raise BackupFreezeError("invalid-freeze-timeout") from error
        if not math.isfinite(timeout) or timeout <= 0:
            raise BackupFreezeError("invalid-freeze-timeout")

        with self._condition:
            if self._phase != "open":
                raise BackupFreezeError("freeze-already-started")
            self._phase = "draining"
            self._accepting_writes = False
            self._accepting_janitor = False
            self._listener_open = False
            self._condition.notify_all()

            deadline = time.monotonic() + timeout
            while self._active:
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    self._phase = "timed-out"
                    self._condition.notify_all()
                    raise BackupFreezeError("freeze-timeout")
                self._condition.wait(remaining)

            self._writer_pool_open = False
            snapshot = FreezeSnapshot(
                self.run_id,
                self._db_watermark,
                tuple(sorted(self._attempt_sequences.items())),
                logical_payload_bytes,
            )
            self._snapshot = snapshot
            self._phase = "frozen"
            self._condition.notify_all()
            return snapshot

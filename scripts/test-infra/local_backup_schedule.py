"""Fake-clock backup schedule, age alert, and local success-record fixture."""

from __future__ import annotations

from collections.abc import Callable
from dataclasses import dataclass
import os
from pathlib import Path
import re
import stat
import tempfile
import time


RUN_ID_RE = re.compile(r"^[a-z0-9][a-z0-9-]{0,48}$")
BACKUP_FAILURE_REASON = "backup-execution-failed"
SUCCESS_RECORD_FAILURE_REASON = "success-record-failed"
AGE_ALERT_REASON = "backup-age-over-threshold"


class BackupScheduleFixtureError(ValueError):
    """Raised when a local backup schedule fixture violates its contract."""


@dataclass(frozen=True, slots=True)
class LocalSchedulePolicy:
    interval_seconds: int = 12 * 60 * 60
    persistent: bool = True
    randomized_delay_max_seconds: int = 900
    rpo_seconds: int = 24 * 60 * 60
    age_alert_seconds: int = 20 * 60 * 60

    def snapshot(self) -> dict[str, int | bool]:
        return {
            "interval_seconds": self.interval_seconds,
            "persistent": self.persistent,
            "randomized_delay_max_seconds": self.randomized_delay_max_seconds,
            "rpo_seconds": self.rpo_seconds,
            "age_alert_seconds": self.age_alert_seconds,
        }

    @property
    def maximum_scheduled_gap(self) -> int:
        return self.interval_seconds + self.randomized_delay_max_seconds

    def next_scheduled_at(self, previous_scheduled_at: int, jitter_seconds: int) -> int:
        _validate_jitter(jitter_seconds, self.randomized_delay_max_seconds)
        return previous_scheduled_at + self.interval_seconds + jitter_seconds

    def invocation_at(self, now: int, scheduled_at: int, jitter_seconds: int) -> int:
        _validate_jitter(jitter_seconds, self.randomized_delay_max_seconds)
        if now > scheduled_at and self.persistent:
            return now + jitter_seconds
        return scheduled_at + jitter_seconds


DEFAULT_POLICY = LocalSchedulePolicy()


def _validate_jitter(jitter_seconds: int, maximum: int) -> None:
    if type(jitter_seconds) is not int or not 0 <= jitter_seconds <= maximum:
        raise BackupScheduleFixtureError("jitter-out-of-range")


def _canonical_record_parent(path: Path) -> Path:
    if not path.is_absolute() or path.name in ("", ".", ".."):
        raise BackupScheduleFixtureError("invalid-success-record-path")
    try:
        canonical = path.parent.resolve(strict=True)
    except OSError as error:
        raise BackupScheduleFixtureError("invalid-success-record-path") from error
    if canonical != path.parent:
        raise BackupScheduleFixtureError("invalid-success-record-path")

    current = path.parent
    while True:
        try:
            metadata = current.lstat()
        except OSError as error:
            raise BackupScheduleFixtureError("invalid-success-record-path") from error
        if stat.S_ISLNK(metadata.st_mode) or not stat.S_ISDIR(metadata.st_mode):
            raise BackupScheduleFixtureError("invalid-success-record-path")
        if current == current.parent:
            break
        current = current.parent
    if path.is_symlink():
        raise BackupScheduleFixtureError("invalid-success-record-path")
    return canonical


def _write_timestamp_atomically(path: Path, timestamp: int) -> None:
    parent = _canonical_record_parent(path)

    descriptor, temporary_name = tempfile.mkstemp(
        prefix=".backup-success.", suffix=".tmp", dir=parent
    )
    temporary = Path(temporary_name)
    try:
        os.fchmod(descriptor, 0o600)
        with os.fdopen(descriptor, "w", encoding="ascii") as output:
            output.write(f"{timestamp}\n")
            output.flush()
            os.fsync(output.fileno())
        os.replace(temporary, path)
    except OSError as error:
        try:
            os.close(descriptor)
        except OSError:
            pass
        raise BackupScheduleFixtureError("success-record-write-failed") from error
    finally:
        temporary.unlink(missing_ok=True)


def _read_timestamp(path: Path) -> int:
    if path.is_symlink() or not path.is_file():
        raise BackupScheduleFixtureError("invalid-success-record")
    try:
        descriptor = os.open(path, os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW)
    except OSError as error:
        raise BackupScheduleFixtureError("invalid-success-record") from error
    try:
        metadata = os.fstat(descriptor)
        if not stat.S_ISREG(metadata.st_mode) or stat.S_IMODE(metadata.st_mode) != 0o600:
            raise BackupScheduleFixtureError("invalid-success-record")
        content = os.read(descriptor, 32)
        if os.read(descriptor, 1):
            raise BackupScheduleFixtureError("invalid-success-record")
    finally:
        os.close(descriptor)

    if re.fullmatch(rb"[0-9]{1,16}\n", content) is None:
        raise BackupScheduleFixtureError("invalid-success-record")
    return int(content[:-1])


class LocalBackupSchedule:
    """Local-only scheduler state that records sanitized event facts."""

    def __init__(
        self,
        run_id: str,
        success_record: Path,
        *,
        policy: LocalSchedulePolicy = DEFAULT_POLICY,
        clock: Callable[[], int] = lambda: int(time.time()),
        last_success_at: int | None = None,
    ) -> None:
        if not isinstance(run_id, str) or not RUN_ID_RE.fullmatch(run_id):
            raise BackupScheduleFixtureError("invalid-run-id")
        self.run_id = run_id
        self.success_record = Path(success_record)
        _canonical_record_parent(self.success_record)
        if run_id not in self.success_record.parent.name:
            raise BackupScheduleFixtureError("run-id-record-scope-mismatch")
        self.policy = policy
        if policy.maximum_scheduled_gap > policy.rpo_seconds:
            raise BackupScheduleFixtureError("schedule-exceeds-rpo")
        self.clock = clock
        self.last_success_at = last_success_at
        self.events: list[dict[str, str | int]] = []

    def run_backup(self, backup: Callable[[], object]) -> bool:
        now = int(self.clock())
        try:
            succeeded = backup() is not False
        except Exception:
            succeeded = False

        if not succeeded:
            self.events.append(
                {
                    "event": "backup-failed",
                    "run_id": self.run_id,
                    "reason_code": BACKUP_FAILURE_REASON,
                }
            )
            return False

        try:
            _write_timestamp_atomically(self.success_record, now)
            recorded = _read_timestamp(self.success_record)
            if recorded != now:
                raise BackupScheduleFixtureError("success-record-mismatch")
        except (OSError, BackupScheduleFixtureError):
            self.events.append(
                {
                    "event": "backup-failed",
                    "run_id": self.run_id,
                    "reason_code": SUCCESS_RECORD_FAILURE_REASON,
                }
            )
            return False

        self.last_success_at = recorded
        self.events.append(
            {"event": "backup-succeeded", "run_id": self.run_id, "timestamp": recorded}
        )
        return True

    def check_backup_age(self, *, now: int | None = None) -> bool:
        checked_at = int(self.clock()) if now is None else now
        if self.last_success_at is None:
            age_seconds = None
        else:
            age_seconds = max(0, checked_at - self.last_success_at)
        if age_seconds is not None and age_seconds <= self.policy.age_alert_seconds:
            return False

        event: dict[str, str | int] = {
            "event": "backup-age-alert",
            "run_id": self.run_id,
            "reason_code": AGE_ALERT_REASON,
        }
        if age_seconds is not None:
            event["age_seconds"] = age_seconds
        self.events.append(event)
        return True

#!/usr/bin/env python3
"""Local-only model for maintenance silence and backup continuation."""

from __future__ import annotations

from dataclasses import dataclass
import os
from pathlib import Path
import re
import tempfile
import time
from typing import Callable, Mapping


RUN_ID_RE = re.compile(r"^[a-z0-9][a-z0-9-]{0,48}$")
TTL_RE = re.compile(r"^[0-9]{1,4}$")
DEFAULT_TTL_SECONDS = 1200
MAX_TTL_SECONDS = 1200
ALERT_NAMES = (
    "orion_synthetic_readiness_failure",
    "orion_synthetic_restart_notice",
)
FAILURE_REASON = "alertmanager-unavailable"
METRIC_NAME = "orion_backup_silence_failures_total"


class MaintenanceFixtureError(ValueError):
    """Raised when the local maintenance fixture violates its contract."""


class AlertmanagerUnavailable(RuntimeError):
    """Synthetic alert service failure used only by the local fixture."""


@dataclass(frozen=True, slots=True)
class SilenceMatcher:
    name: str
    operator: str
    value: str

    def matches(self, alert: Mapping[str, str]) -> bool:
        return (
            self.name == "alertname"
            and self.operator == "=~"
            and re.fullmatch(self.value, alert.get(self.name, "")) is not None
        )


@dataclass(frozen=True, slots=True)
class LocalSilence:
    run_id: str
    starts_at: float
    ends_at: float
    matcher: SilenceMatcher

    def suppresses(self, alert: Mapping[str, str], now: float) -> bool:
        return self.starts_at <= now < self.ends_at and self.matcher.matches(alert)


def resolve_fixture_ttl(environment: Mapping[str, str]) -> int:
    """Resolve the smoke-only TTL override; this module has no production path."""

    if environment.get("ORION_SMOKE") != "1":
        raise MaintenanceFixtureError("local-smoke-mode-required")
    run_id = environment.get("RUN_ID", "")
    if not RUN_ID_RE.fullmatch(run_id):
        raise MaintenanceFixtureError("valid-run-id-required")

    value = environment.get("ORION_TEST_SILENCE_SECONDS")
    if value is None:
        return DEFAULT_TTL_SECONDS
    if not TTL_RE.fullmatch(value):
        raise MaintenanceFixtureError("invalid-test-silence-seconds")
    ttl = int(value)
    if not 1 <= ttl <= MAX_TTL_SECONDS:
        raise MaintenanceFixtureError("test-silence-seconds-out-of-range")
    return ttl


def build_matcher(alert_names: tuple[str, ...] = ALERT_NAMES) -> SilenceMatcher:
    if tuple(sorted(alert_names)) != tuple(sorted(ALERT_NAMES)):
        raise MaintenanceFixtureError("unapproved-silence-alert-set")
    pattern = "^(?:" + "|".join(re.escape(name) for name in sorted(ALERT_NAMES)) + ")$"
    return SilenceMatcher(name="alertname", operator="=~", value=pattern)


class LocalBackupMaintenance:
    """Fake-clock silence and backup behavior with RUN_ID-local telemetry."""

    def __init__(
        self,
        run_id: str,
        metric_path: Path,
        *,
        clock: Callable[[], float] = time.time,
    ) -> None:
        if not isinstance(run_id, str) or not RUN_ID_RE.fullmatch(run_id):
            raise MaintenanceFixtureError("invalid-run-id")
        self.run_id = run_id
        self.metric_path = Path(metric_path)
        if run_id not in self.metric_path.parent.name:
            raise MaintenanceFixtureError("run-id-metric-scope-mismatch")
        self.clock = clock
        self.failure_count = 0
        self.silence: LocalSilence | None = None
        self.logs: list[dict[str, str]] = []

    def create_silence(self, ttl_seconds: int) -> LocalSilence:
        if type(ttl_seconds) is not int or not 1 <= ttl_seconds <= MAX_TTL_SECONDS:
            raise MaintenanceFixtureError("test-silence-seconds-out-of-range")
        now = self.clock()
        silence = LocalSilence(
            run_id=self.run_id,
            starts_at=now,
            ends_at=now + ttl_seconds,
            matcher=build_matcher(),
        )
        self.silence = silence
        return silence

    def _publish_failure_counter(self) -> None:
        parent = self.metric_path.parent
        if parent.is_symlink() or not parent.is_dir() or self.metric_path.is_symlink():
            raise MaintenanceFixtureError("invalid-run-metric-path")
        content = (
            "# HELP orion_backup_silence_failures_total Local synthetic silence API failures\n"
            "# TYPE orion_backup_silence_failures_total counter\n"
            f"{METRIC_NAME} {self.failure_count}\n"
        )
        descriptor, temporary_name = tempfile.mkstemp(
            prefix=f".{METRIC_NAME}.",
            suffix=".tmp",
            dir=parent,
        )
        temporary = Path(temporary_name)
        try:
            os.fchmod(descriptor, 0o600)
            with os.fdopen(descriptor, "w", encoding="utf-8") as output:
                output.write(content)
                output.flush()
                os.fsync(output.fileno())
            os.replace(temporary, self.metric_path)
        finally:
            temporary.unlink(missing_ok=True)

    def run_before_backup(
        self,
        *,
        ttl_seconds: int,
        alert_service_available: bool,
        backup: Callable[[], object],
    ) -> object:
        """Attempt local silence, then invoke the synthetic backup exactly once."""

        if alert_service_available:
            self.create_silence(ttl_seconds)
            self.logs.append({"event": "maintenance-silence-created", "run_id": self.run_id})
        else:
            try:
                raise AlertmanagerUnavailable("synthetic endpoint and secret details must not be logged")
            except AlertmanagerUnavailable:
                self.failure_count += 1
                try:
                    self._publish_failure_counter()
                except (OSError, MaintenanceFixtureError):
                    self.logs.append(
                        {
                            "event": "maintenance-counter-publication-failed",
                            "run_id": self.run_id,
                            "reason_code": "counter-publication-failed",
                        }
                    )
                self.logs.append(
                    {
                        "event": "maintenance-silence-failed",
                        "run_id": self.run_id,
                        "reason_code": FAILURE_REASON,
                    }
                )
        return backup()

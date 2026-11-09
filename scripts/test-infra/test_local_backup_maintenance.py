#!/usr/bin/env python3
"""Offline RUN_ID fixtures for maintenance silence failure behavior."""

from __future__ import annotations

import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch


sys.dont_write_bytecode = True
SCRIPT_DIR = Path(__file__).resolve().parent
sys.path.insert(0, str(SCRIPT_DIR))

import local_backup_maintenance as MAINTENANCE


def scoped_run_id(suffix: str) -> str:
    base = os.environ.get("RUN_ID", "prd-63-fixture")
    if not MAINTENANCE.RUN_ID_RE.fullmatch(base):
        raise RuntimeError("RUN_ID is invalid for the local maintenance fixture")
    prefix = base[: 48 - len(suffix)].rstrip("-")
    return f"{prefix}-{suffix}"


class FakeClock:
    def __init__(self, now: float = 1000.0) -> None:
        self.now = now

    def __call__(self) -> float:
        return self.now


class LocalBackupMaintenanceTests(unittest.TestCase):
    def setUp(self) -> None:
        self.run_id = scoped_run_id("a")
        self.temporary = tempfile.TemporaryDirectory(prefix=f"orion2-{self.run_id}-")
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.clock = FakeClock()
        self.metric = self.root / "orion_backup_silence_failures.prom"
        self.fixture = MAINTENANCE.LocalBackupMaintenance(
            self.run_id,
            self.metric,
            clock=self.clock,
        )

    def test_smoke_ttl_default_and_bounds(self) -> None:
        base = {"ORION_SMOKE": "1", "RUN_ID": self.run_id}
        self.assertEqual(MAINTENANCE.resolve_fixture_ttl(base), 1200)
        self.assertEqual(
            MAINTENANCE.resolve_fixture_ttl({**base, "ORION_TEST_SILENCE_SECONDS": "1"}),
            1,
        )
        self.assertEqual(
            MAINTENANCE.resolve_fixture_ttl({**base, "ORION_TEST_SILENCE_SECONDS": "1200"}),
            1200,
        )
        for value in ("0", "1201", "-1", "+1", "1.5", "secret"):
            with self.subTest(value=value), self.assertRaises(MAINTENANCE.MaintenanceFixtureError):
                MAINTENANCE.resolve_fixture_ttl({**base, "ORION_TEST_SILENCE_SECONDS": value})

    def test_ttl_override_requires_smoke_and_valid_run_id(self) -> None:
        cases = (
            {"RUN_ID": self.run_id, "ORION_TEST_SILENCE_SECONDS": "1"},
            {"ORION_SMOKE": "1", "ORION_TEST_SILENCE_SECONDS": "1"},
            {"ORION_SMOKE": "1", "RUN_ID": "../outside", "ORION_TEST_SILENCE_SECONDS": "1"},
        )
        for environment in cases:
            with self.subTest(environment=environment), self.assertRaises(MAINTENANCE.MaintenanceFixtureError):
                MAINTENANCE.resolve_fixture_ttl(environment)

    def test_matcher_is_exactly_the_two_synthetic_alerts(self) -> None:
        silence = self.fixture.create_silence(1200)
        self.assertEqual(
            silence.matcher.value,
            "^(?:orion_synthetic_readiness_failure|orion_synthetic_restart_notice)$",
        )
        self.assertTrue(silence.suppresses({"alertname": MAINTENANCE.ALERT_NAMES[0]}, 1001.0))
        self.assertTrue(silence.suppresses({"alertname": MAINTENANCE.ALERT_NAMES[1]}, 1001.0))
        self.assertFalse(silence.suppresses({"alertname": "orion_backup_failed"}, 1001.0))
        with self.assertRaisesRegex(MAINTENANCE.MaintenanceFixtureError, "unapproved-silence-alert-set"):
            MAINTENANCE.build_matcher((*MAINTENANCE.ALERT_NAMES, "all-alerts"))

    def test_silence_expires_at_the_fake_clock_deadline(self) -> None:
        silence = self.fixture.create_silence(2)
        alert = {"alertname": MAINTENANCE.ALERT_NAMES[0]}
        self.assertTrue(silence.suppresses(alert, 1001.999))
        self.assertFalse(silence.suppresses(alert, 1002.0))

    def test_successful_silence_does_not_increment_failure_counter(self) -> None:
        calls: list[str] = []
        result = self.fixture.run_before_backup(
            ttl_seconds=1200,
            alert_service_available=True,
            backup=lambda: calls.append("backup") or "backup-result",
        )
        self.assertEqual(result, "backup-result")
        self.assertEqual(calls, ["backup"])
        self.assertEqual(self.fixture.failure_count, 0)
        self.assertEqual(self.fixture.logs, [{"event": "maintenance-silence-created", "run_id": self.run_id}])
        self.assertFalse(self.metric.exists())

    def test_service_failure_atomically_records_safe_counter_and_continues_backup(self) -> None:
        calls: list[str] = []
        result = self.fixture.run_before_backup(
            ttl_seconds=1200,
            alert_service_available=False,
            backup=lambda: calls.append("backup") or "backup-result",
        )
        self.assertEqual(result, "backup-result")
        self.assertEqual(calls, ["backup"])
        self.assertEqual(self.fixture.failure_count, 1)
        self.assertIsNone(self.fixture.silence)
        self.assertEqual(
            self.fixture.logs,
            [
                {
                    "event": "maintenance-silence-failed",
                    "run_id": self.run_id,
                    "reason_code": MAINTENANCE.FAILURE_REASON,
                }
            ],
        )
        text = self.metric.read_text(encoding="utf-8")
        self.assertIn("# TYPE orion_backup_silence_failures_total counter\n", text)
        self.assertTrue(text.endswith("orion_backup_silence_failures_total 1\n"))
        self.assertFalse(list(self.root.glob(".orion_backup_silence_failures_total.*.tmp")))
        self.assertNotIn("synthetic endpoint", str(self.fixture.logs))
        self.assertNotIn("secret", str(self.fixture.logs))
        self.assertNotIn("silence-created", str(self.fixture.logs))

    def test_repeated_service_failures_publish_a_monotonic_counter(self) -> None:
        calls = 0

        def backup() -> int:
            nonlocal calls
            calls += 1
            return calls

        self.assertEqual(
            self.fixture.run_before_backup(
                ttl_seconds=1,
                alert_service_available=False,
                backup=backup,
            ),
            1,
        )
        self.assertEqual(
            self.fixture.run_before_backup(
                ttl_seconds=1,
                alert_service_available=False,
                backup=backup,
            ),
            2,
        )
        self.assertEqual(self.fixture.failure_count, 2)
        self.assertTrue(self.metric.read_text(encoding="utf-8").endswith("orion_backup_silence_failures_total 2\n"))

    def test_counter_publication_failure_does_not_block_backup(self) -> None:
        calls: list[str] = []
        with patch.object(
            self.fixture,
            "_publish_failure_counter",
            side_effect=OSError("synthetic secret endpoint detail"),
        ):
            result = self.fixture.run_before_backup(
                ttl_seconds=1200,
                alert_service_available=False,
                backup=lambda: calls.append("backup") or "backup-result",
            )
        self.assertEqual(result, "backup-result")
        self.assertEqual(calls, ["backup"])
        self.assertEqual(
            self.fixture.logs,
            [
                {
                    "event": "maintenance-counter-publication-failed",
                    "run_id": self.run_id,
                    "reason_code": "counter-publication-failed",
                },
                {
                    "event": "maintenance-silence-failed",
                    "run_id": self.run_id,
                    "reason_code": MAINTENANCE.FAILURE_REASON,
                },
            ],
        )
        self.assertNotIn("secret endpoint detail", str(self.fixture.logs))

    def test_failure_counter_and_silence_are_isolated_by_run_id(self) -> None:
        other_id = scoped_run_id("b")
        other_root = self.root / other_id
        other_root.mkdir()
        other = MAINTENANCE.LocalBackupMaintenance(
            other_id,
            other_root / "orion_backup_silence_failures.prom",
            clock=self.clock,
        )
        self.fixture.run_before_backup(
            ttl_seconds=1,
            alert_service_available=False,
            backup=lambda: None,
        )
        other.run_before_backup(
            ttl_seconds=1,
            alert_service_available=True,
            backup=lambda: None,
        )
        self.assertEqual(self.fixture.failure_count, 1)
        self.assertEqual(other.failure_count, 0)
        self.assertTrue(self.metric.exists())
        self.assertFalse(other.metric_path.exists())
        self.assertEqual(other.silence.run_id, other_id)

    def test_metric_path_must_be_scoped_to_its_run_id(self) -> None:
        foreign = self.root / "foreign"
        foreign.mkdir()
        with self.assertRaisesRegex(MAINTENANCE.MaintenanceFixtureError, "run-id-metric-scope-mismatch"):
            MAINTENANCE.LocalBackupMaintenance(
                self.run_id,
                foreign / "orion_backup_silence_failures.prom",
                clock=self.clock,
            )


if __name__ == "__main__":
    unittest.main(verbosity=2)

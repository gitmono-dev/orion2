#!/usr/bin/env python3
"""Offline fake-clock fixtures for local backup scheduling and alerts."""

from __future__ import annotations

import os
from pathlib import Path
import stat
import sys
import tempfile
import unittest


sys.dont_write_bytecode = True
SCRIPT_DIR = Path(__file__).resolve().parent
sys.path.insert(0, str(SCRIPT_DIR))

from local_backup_schedule import (
    AGE_ALERT_REASON,
    BACKUP_FAILURE_REASON,
    DEFAULT_POLICY,
    BackupScheduleFixtureError,
    LocalBackupSchedule,
)


def scoped_run_id(suffix: str) -> str:
    base = os.environ.get("RUN_ID", "prd-28-fixture")
    if not base or any(character not in "abcdefghijklmnopqrstuvwxyz0123456789-" for character in base):
        raise RuntimeError("RUN_ID is invalid for the local backup schedule fixture")
    prefix = base[: 48 - len(suffix)].rstrip("-")
    return f"{prefix}-{suffix}"


class FakeClock:
    def __init__(self, now: int = 1_700_000_000) -> None:
        self.now = now

    def __call__(self) -> int:
        return self.now


class LocalBackupScheduleTests(unittest.TestCase):
    def setUp(self) -> None:
        self.run_id = scoped_run_id("a")
        self.temporary = tempfile.TemporaryDirectory(prefix=f"orion2-{self.run_id}-")
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.clock = FakeClock()
        self.record = self.root / "backup-success.timestamp"
        self.schedule = LocalBackupSchedule(
            self.run_id,
            self.record,
            clock=self.clock,
        )

    def test_schedule_snapshot_preserves_interval_persistence_and_jitter(self) -> None:
        self.assertEqual(
            DEFAULT_POLICY.snapshot(),
            {
                "interval_seconds": 43_200,
                "persistent": True,
                "randomized_delay_max_seconds": 900,
                "rpo_seconds": 86_400,
                "age_alert_seconds": 72_000,
            },
        )
        self.assertEqual(DEFAULT_POLICY.maximum_scheduled_gap, 44_100)

    def test_fake_clock_schedule_stays_within_the_rpo_at_jitter_bounds(self) -> None:
        scheduled_at = 0
        gaps: list[int] = []
        for jitter in (0, 900) * 6:
            next_at = DEFAULT_POLICY.next_scheduled_at(scheduled_at, jitter)
            gaps.append(next_at - scheduled_at)
            scheduled_at = next_at

        self.assertEqual(min(gaps), 43_200)
        self.assertEqual(max(gaps), 44_100)
        self.assertLessEqual(max(gaps), DEFAULT_POLICY.rpo_seconds)

    def test_persistent_schedule_catches_up_a_missed_deadline(self) -> None:
        scheduled_at = 12 * 60 * 60
        current_time = scheduled_at + 60 * 60

        self.assertEqual(DEFAULT_POLICY.invocation_at(current_time, scheduled_at, 900), current_time + 900)

    def test_jitter_outside_the_declared_bound_is_rejected(self) -> None:
        for jitter in (-1, 901, True):
            with self.subTest(jitter=jitter), self.assertRaises(BackupScheduleFixtureError):
                DEFAULT_POLICY.next_scheduled_at(0, jitter)

    def test_success_writes_and_reads_back_run_scoped_timestamp_atomically(self) -> None:
        self.assertTrue(self.schedule.run_backup(lambda: True))

        self.assertEqual(self.record.read_text(encoding="ascii"), f"{self.clock.now}\n")
        self.assertEqual(stat.S_IMODE(self.record.stat().st_mode), 0o600)
        self.assertEqual(self.schedule.last_success_at, self.clock.now)
        self.assertEqual(
            self.schedule.events,
            [{"event": "backup-succeeded", "run_id": self.run_id, "timestamp": self.clock.now}],
        )
        self.assertFalse(list(self.root.glob(".backup-success.*.tmp")))

    def test_success_replaces_the_prior_timestamp(self) -> None:
        self.record.write_text("1699999999\n", encoding="ascii")
        self.record.chmod(0o600)
        self.clock.now += 1

        self.assertTrue(self.schedule.run_backup(lambda: True))
        self.assertEqual(self.record.read_text(encoding="ascii"), f"{self.clock.now}\n")

    def test_age_exactly_at_threshold_does_not_alert(self) -> None:
        self.schedule.last_success_at = self.clock.now - DEFAULT_POLICY.age_alert_seconds

        self.assertFalse(self.schedule.check_backup_age(now=self.clock.now))
        self.assertEqual(self.schedule.events, [])

    def test_age_above_threshold_emits_a_fixed_event_without_changing_timestamp(self) -> None:
        self.schedule.last_success_at = self.clock.now - DEFAULT_POLICY.age_alert_seconds - 1
        previous_success = self.schedule.last_success_at

        self.assertTrue(self.schedule.check_backup_age(now=self.clock.now))
        self.assertEqual(self.schedule.last_success_at, previous_success)
        self.assertEqual(
            self.schedule.events,
            [
                {
                    "event": "backup-age-alert",
                    "run_id": self.run_id,
                    "reason_code": AGE_ALERT_REASON,
                    "age_seconds": DEFAULT_POLICY.age_alert_seconds + 1,
                }
            ],
        )

    def test_backup_failure_emits_one_redacted_event_and_keeps_last_success(self) -> None:
        self.record.write_text("1699999000\n", encoding="ascii")
        self.record.chmod(0o600)
        self.schedule.last_success_at = 1_699_999_000
        calls: list[str] = []

        def fail_backup() -> None:
            calls.append("backup")
            raise RuntimeError("secret payload")

        result = self.schedule.run_backup(fail_backup)

        self.assertFalse(result)
        self.assertEqual(calls, ["backup"])
        self.assertEqual(self.record.read_text(encoding="ascii"), "1699999000\n")
        self.assertEqual(self.schedule.last_success_at, 1_699_999_000)
        self.assertEqual(
            self.schedule.events,
            [
                {
                    "event": "backup-failed",
                    "run_id": self.run_id,
                    "reason_code": BACKUP_FAILURE_REASON,
                }
            ],
        )
        self.assertNotIn("secret payload", str(self.schedule.events))

    def test_missing_success_is_reported_without_exposing_data(self) -> None:
        self.assertTrue(self.schedule.check_backup_age(now=self.clock.now))
        self.assertEqual(
            self.schedule.events,
            [
                {
                    "event": "backup-age-alert",
                    "run_id": self.run_id,
                    "reason_code": AGE_ALERT_REASON,
                }
            ],
        )

    def test_invalid_run_id_scope_is_rejected(self) -> None:
        other = self.root / "other-run" / "timestamp"
        other.parent.mkdir()
        with self.assertRaisesRegex(BackupScheduleFixtureError, "run-id-record-scope-mismatch"):
            LocalBackupSchedule(self.run_id, other, clock=self.clock)

    def test_relative_or_symlinked_record_roots_are_rejected(self) -> None:
        with self.assertRaisesRegex(BackupScheduleFixtureError, "invalid-success-record-path"):
            LocalBackupSchedule(self.run_id, Path("relative") / "timestamp", clock=self.clock)

        alias = self.root / "alias"
        alias.symlink_to(self.root, target_is_directory=True)
        with self.assertRaisesRegex(BackupScheduleFixtureError, "invalid-success-record-path"):
            LocalBackupSchedule(self.run_id, alias / "timestamp", clock=self.clock)


if __name__ == "__main__":
    unittest.main(verbosity=2)

#!/usr/bin/env python3
"""Offline concurrency fixtures for the local backup freeze protocol."""

from __future__ import annotations

from dataclasses import FrozenInstanceError, fields
import importlib.util
import os
from pathlib import Path
import sys
import threading
import time
import unittest


SCRIPT_DIR = Path(__file__).resolve().parent
MODULE_PATH = SCRIPT_DIR / "local_backup_freeze.py"
sys.dont_write_bytecode = True
SPEC = importlib.util.spec_from_file_location("local_backup_freeze", MODULE_PATH)
if SPEC is None or SPEC.loader is None:
    raise RuntimeError("local backup freeze fixture is missing")
FREEZE = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = FREEZE
SPEC.loader.exec_module(FREEZE)

LOGICAL_ONE_GIB = 1024**3


def scoped_run_id(suffix: str) -> str:
    base = os.environ.get("RUN_ID", "prd-60-fixture")
    if not isinstance(base, str) or not FREEZE.RUN_ID_RE.fullmatch(base):
        raise RuntimeError("RUN_ID is invalid for the local backup freeze fixture")
    prefix = base[: 48 - len(suffix)].rstrip("-")
    return f"{prefix}-{suffix}"


class LocalBackupFreezeTests(unittest.TestCase):
    def setUp(self) -> None:
        self.run_id = scoped_run_id("a")
        self.freeze = FREEZE.LocalBackupFreeze(self.run_id)

    def test_freeze_closes_admission_and_drains_before_snapshot(self) -> None:
        first = self.freeze.begin_write("attempt-a")
        self.assertEqual(self.freeze.commit_write(first), 1)

        write_a = self.freeze.begin_write("attempt-a")
        write_b = self.freeze.begin_write("attempt-b")
        janitor = self.freeze.begin_janitor_operation()
        snapshots: list[FREEZE.FreezeSnapshot] = []
        errors: list[BaseException] = []

        def freeze_in_thread() -> None:
            try:
                snapshots.append(self.freeze.freeze(LOGICAL_ONE_GIB, timeout_seconds=2.0))
            except BaseException as error:  # surfaced in the test thread below
                errors.append(error)

        thread = threading.Thread(target=freeze_in_thread)
        thread.start()
        try:
            self.assertTrue(self.freeze.wait_for_phase("draining", 1.0))
            status = self.freeze.status()
            self.assertFalse(status.accepting_writes)
            self.assertFalse(status.accepting_janitor)
            self.assertFalse(status.listener_open)
            self.assertTrue(status.writer_pool_open)
            self.assertEqual((status.in_flight_writes, status.in_flight_janitor), (2, 1))
            with self.assertRaisesRegex(FREEZE.BackupFreezeError, "snapshot-not-ready"):
                self.freeze.read_snapshot(self.run_id)
            with self.assertRaisesRegex(FREEZE.BackupFreezeError, "writes-frozen"):
                self.freeze.begin_write("attempt-late")
            with self.assertRaisesRegex(FREEZE.BackupFreezeError, "janitor-frozen"):
                self.freeze.begin_janitor_operation()

            self.assertEqual(self.freeze.commit_write(write_a), 2)
            self.assertEqual(snapshots, [])
            self.freeze.finish_janitor_operation(janitor)
            self.assertEqual(snapshots, [])
            self.assertEqual(self.freeze.commit_write(write_b), 3)
            thread.join(timeout=1.0)
            self.assertFalse(thread.is_alive())
            self.assertEqual(errors, [])
            self.assertEqual(len(snapshots), 1)

            snapshot = snapshots[0]
            self.assertEqual(snapshot.run_id, self.run_id)
            self.assertEqual(snapshot.db_watermark, 3)
            self.assertEqual(snapshot.attempt_sequences, (("attempt-a", 2), ("attempt-b", 1)))
            self.assertEqual(snapshot.logical_payload_bytes, LOGICAL_ONE_GIB)
            final = self.freeze.status()
            self.assertEqual(final.phase, "frozen")
            self.assertFalse(final.listener_open)
            self.assertFalse(final.writer_pool_open)
            self.assertEqual((final.in_flight_writes, final.in_flight_janitor), (0, 0))
        finally:
            thread.join(timeout=1.0)
            for operation in (write_a, write_b, janitor):
                try:
                    self.freeze.abandon(operation)
                except FREEZE.BackupFreezeError:
                    pass

    def test_abandoned_write_is_not_in_the_committed_watermark(self) -> None:
        operation = self.freeze.begin_write("attempt-uncommitted")
        self.freeze.abandon(operation)
        snapshot = self.freeze.freeze(0)
        self.assertEqual(snapshot.db_watermark, 0)
        self.assertEqual(snapshot.attempt_sequences, ())

    def test_freeze_timeout_does_not_publish_a_partial_snapshot(self) -> None:
        operation = self.freeze.begin_write("attempt-held")
        with self.assertRaisesRegex(FREEZE.BackupFreezeError, "freeze-timeout"):
            self.freeze.freeze(0, timeout_seconds=0.001)
        status = self.freeze.status()
        self.assertEqual(status.phase, "timed-out")
        self.assertFalse(status.accepting_writes)
        self.assertFalse(status.accepting_janitor)
        self.assertFalse(status.listener_open)
        self.assertTrue(status.writer_pool_open)
        self.assertEqual(status.in_flight_writes, 1)
        with self.assertRaisesRegex(FREEZE.BackupFreezeError, "snapshot-not-ready"):
            self.freeze.read_snapshot(self.run_id)
        self.freeze.abandon(operation)

    def test_run_id_isolation_rejects_foreign_operations_and_snapshots(self) -> None:
        other_id = scoped_run_id("b")
        other = FREEZE.LocalBackupFreeze(other_id)
        operation = self.freeze.begin_write("attempt-a")
        with self.assertRaisesRegex(FREEZE.BackupFreezeError, "run-id-mismatch"):
            other.commit_write(operation)
        self.freeze.abandon(operation)
        snapshot = self.freeze.freeze(0)
        with self.assertRaisesRegex(FREEZE.BackupFreezeError, "run-id-mismatch"):
            other.read_snapshot(snapshot.run_id)

    def test_run_and_attempt_ids_are_validated(self) -> None:
        with self.assertRaisesRegex(FREEZE.BackupFreezeError, "invalid-run-id"):
            FREEZE.LocalBackupFreeze("../outside")
        with self.assertRaisesRegex(FREEZE.BackupFreezeError, "invalid-attempt-id"):
            self.freeze.begin_write("../attempt")
        with self.assertRaisesRegex(FREEZE.BackupFreezeError, "invalid-logical-payload-size"):
            self.freeze.freeze(True)

    def test_snapshot_is_immutable_and_freeze_is_single_use(self) -> None:
        operation = self.freeze.begin_write("attempt-a")
        self.freeze.commit_write(operation)
        snapshot = self.freeze.freeze(12)
        with self.assertRaises(FrozenInstanceError):
            snapshot.db_watermark = 99
        with self.assertRaisesRegex(FREEZE.BackupFreezeError, "freeze-already-started"):
            self.freeze.freeze(12)
        self.assertIs(self.freeze.read_snapshot(self.run_id), snapshot)

    def test_one_gib_logical_payload_is_metadata_only_and_bounded(self) -> None:
        started = time.monotonic()
        snapshot = self.freeze.freeze(LOGICAL_ONE_GIB)
        elapsed = time.monotonic() - started
        self.assertEqual(snapshot.logical_payload_bytes, LOGICAL_ONE_GIB)
        self.assertLess(elapsed, 900.0)
        self.assertEqual(
            {item.name for item in fields(snapshot)},
            {"run_id", "db_watermark", "attempt_sequences", "logical_payload_bytes"},
        )


if __name__ == "__main__":
    unittest.main(verbosity=2)

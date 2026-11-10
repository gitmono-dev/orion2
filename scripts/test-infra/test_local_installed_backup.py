#!/usr/bin/env python3
"""Offline checks for the read-only installed backup fixture."""

from __future__ import annotations

import os
from pathlib import Path
import stat
import sys
import tempfile
import unittest
from unittest import mock


sys.dont_write_bytecode = True
SCRIPT_DIR = Path(__file__).resolve().parent
sys.path.insert(0, str(SCRIPT_DIR))

import local_installed_backup as installed
from local_backup_repository import list_complete_backups


class LocalInstalledBackupTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temporary = tempfile.TemporaryDirectory(prefix="orion2-prd-66-fixture-")
        self.work = Path(self.temporary.name).resolve()
        self.work.chmod(0o700)
        (self.work / "source").mkdir()
        (self.work / "source/database.dump").write_bytes(b"synthetic database\n")
        (self.work / "source/objects.index").write_bytes(b"synthetic objects\n")
        self.run_id = "prd-66-fixture"

    def tearDown(self) -> None:
        self.temporary.cleanup()

    def test_backup_and_restore_verify_members_without_checkout(self) -> None:
        installed.backup(self.work, self.run_id, "manual-001")
        installed.restore(self.work, self.run_id, "manual-001")
        records = list_complete_backups(
            self.work / self.run_id / "backup-repository", self.run_id
        )
        self.assertEqual(len(records), 1)
        self.assertEqual(
            (self.work / "restored/manual-001/database.dump").read_bytes(),
            b"synthetic database\n",
        )

    def test_second_backup_reuses_existing_repository(self) -> None:
        installed.backup(self.work, self.run_id, "manual-001")
        installed.backup(self.work, self.run_id, "timer-001")
        installed.restore(self.work, self.run_id, "timer-001")
        self.assertEqual(
            len(list_complete_backups(self.work / self.run_id / "backup-repository", self.run_id)),
            2,
        )

    def test_representative_data_limit_and_restore_tampering_are_rejected(self) -> None:
        with mock.patch.object(installed, "MAX_REPRESENTATIVE_BYTES", 4):
            with self.assertRaisesRegex(ValueError, "64-mib"):
                installed.backup(self.work, self.run_id, "too-large")
        installed.backup(self.work, self.run_id, "manual-001")
        member = self.work / self.run_id / "backup-repository/manual-001/database.dump"
        member.chmod(0o600)
        member.write_bytes(b"changed")
        with self.assertRaisesRegex(ValueError, "checksum"):
            installed.restore(self.work, self.run_id, "manual-001")

    def test_timer_requires_exact_installed_command(self) -> None:
        service = self.work / "orion2-installed-backup.service"
        timer = self.work / "orion2-installed-backup.timer"
        install = self.work / "installed"
        install.mkdir()
        timer.write_text("[Timer]\nOnCalendar=*-*-* 00:00:00\nPersistent=true\n", encoding="utf-8")
        service.write_text(
            f"[Service]\nType=oneshot\nWorkingDirectory={self.work}\n"
            f"ExecStart={sys.executable} {install}/scripts/test-infra/local_installed_backup.py backup --work {self.work} "
            f"--run-id {self.run_id} --backup-id timer-001\n",
            encoding="utf-8",
        )
        def complete_timer(*args, **kwargs):
            backup = self.work / self.run_id / "backup-repository/timer-001"
            backup.mkdir(parents=True)
            (backup / ".complete").write_text("fixture\n", encoding="ascii")

        with mock.patch.object(installed.subprocess, "run", side_effect=complete_timer) as run:
            installed.run_timer(self.work, self.run_id, install)
        self.assertEqual(run.call_args.kwargs["timeout"], 60)
        with mock.patch.object(installed.subprocess, "run"):
            installed.run_timer(self.work, self.run_id, install)
        service.write_text(
            f"[Service]\nType=oneshot\nExecStart={sys.executable} /checkout/helper.py\n",
            encoding="utf-8",
        )
        with self.assertRaisesRegex(ValueError, "installed-service"):
            installed.run_timer(self.work, self.run_id, install)


if __name__ == "__main__":
    unittest.main(verbosity=2)

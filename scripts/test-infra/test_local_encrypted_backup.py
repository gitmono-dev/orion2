#!/usr/bin/env python3
"""Offline tests for local synthetic backup encryption and success unfreeze."""

from __future__ import annotations

from datetime import datetime, timezone
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest import mock


sys.dont_write_bytecode = True
SCRIPT_DIR = Path(__file__).resolve().parent
sys.path.insert(0, str(SCRIPT_DIR))

import local_backup_freeze as FREEZE
import local_backup_repository as REPOSITORY
import local_encrypted_backup as ENCRYPTED


LOGICAL_ONE_GIB = 1024**3


def fixture_run_id() -> str:
    base = os.environ.get("RUN_ID", "prd-14-fixture")
    if not isinstance(base, str) or not FREEZE.RUN_ID_RE.fullmatch(base):
        raise RuntimeError("RUN_ID is invalid for the local encrypted backup fixture")
    return f"{base[: 48 - len('-enc')].rstrip('-')}-enc"


class LocalEncryptedBackupTests(unittest.TestCase):
    def setUp(self) -> None:
        self.root = Path(tempfile.mkdtemp(prefix="orion2-local-encrypted-backup-"))
        self.run_id = fixture_run_id()
        self.repository = REPOSITORY.create_repository(self.root, self.run_id)
        self.freeze = FREEZE.LocalBackupFreeze(self.run_id)
        committed = self.freeze.begin_write("attempt-a")
        self.freeze.commit_write(committed)
        self.snapshot = self.freeze.freeze(LOGICAL_ONE_GIB)
        self.members = {
            "database.synthetic": b"synthetic-db-row:run=enc;watermark=1\n",
            "object.synthetic": b"synthetic-object:run=enc;payload=small\n",
        }

    def tearDown(self) -> None:
        shutil.rmtree(self.root, ignore_errors=True)

    def _create(self, backup_id: str = "fixture-backup") -> ENCRYPTED.EncryptedBackupResult:
        return ENCRYPTED.create_encrypted_backup(
            self.freeze,
            self.snapshot,
            self.repository,
            self.run_id,
            backup_id,
            datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
            self.members,
        )

    def _attempt(
        self, backup_id: str = "fixture-attempt"
    ) -> ENCRYPTED.EncryptedBackupResult | FREEZE.BackupFailureAlert:
        return ENCRYPTED.attempt_encrypted_backup(
            self.freeze,
            self.snapshot,
            self.repository,
            self.run_id,
            backup_id,
            datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
            self.members,
        )

    def test_complete_encrypted_backup_is_read_back_before_unfreeze(self) -> None:
        result = self._create()
        verified = REPOSITORY.list_complete_backups(self.repository, self.run_id)
        self.assertEqual(len(verified), 1)
        manifest = verified[0]["manifest"]
        self.assertEqual(result.source_watermark, self.snapshot.db_watermark)
        self.assertEqual(manifest["source_watermark"], self.snapshot.db_watermark)
        self.assertEqual(manifest["run_id"], self.run_id)
        self.assertEqual(manifest["key_id"], result.key_id)
        manifest_bytes = (result.path / "manifest.json").read_bytes()
        for plaintext in self.members.values():
            self.assertNotIn(plaintext, manifest_bytes)
        self.assertEqual(
            {entry["name"] for entry in manifest["members"]},
            set(self.members),
        )
        for name, plaintext in self.members.items():
            ciphertext = (result.path / name).read_bytes()
            self.assertTrue(ciphertext.startswith(ENCRYPTED.MAGIC))
            self.assertNotEqual(ciphertext, plaintext)
            self.assertNotIn(plaintext, ciphertext)

        status = self.freeze.status()
        self.assertEqual(status.phase, "complete")
        self.assertTrue(status.accepting_writes)
        self.assertTrue(status.accepting_janitor)
        self.assertTrue(status.listener_open)
        self.assertTrue(status.writer_pool_open)
        write = self.freeze.begin_write("attempt-after-backup")
        self.assertEqual(self.freeze.commit_write(write), 2)
        self.assertFalse(list(self.root.glob("**/.backup-key-*")))

    def test_authentication_binds_run_id_member_key_and_ciphertext(self) -> None:
        plaintext = b"synthetic content for authentication"
        with ENCRYPTED.temporary_test_key(self.root) as key:
            stat_result = key.path.stat()
            self.assertEqual(stat_result.st_mode & 0o777, 0o600)
            original_run = ENCRYPTED.subprocess.run
            argv_seen: list[list[str]] = []

            def capture_argv(
                command: list[str], *args: object, **kwargs: object
            ) -> subprocess.CompletedProcess[bytes]:
                argv_seen.append(command)
                self.assertNotIn(key.secret.hex(), " ".join(command))
                return original_run(command, *args, **kwargs)

            with mock.patch.object(ENCRYPTED.subprocess, "run", side_effect=capture_argv):
                envelope = ENCRYPTED.encrypt_member(plaintext, key, self.run_id, "object.synthetic")
            self.assertEqual(
                ENCRYPTED.decrypt_member(envelope, key, self.run_id, "object.synthetic"),
                plaintext,
            )
            self.assertTrue(argv_seen)

            with self.assertRaisesRegex(ENCRYPTED.LocalEncryptedBackupError, "authentication-failed"):
                ENCRYPTED.decrypt_member(envelope, key, self.run_id + "-other", "object.synthetic")
            with self.assertRaisesRegex(ENCRYPTED.LocalEncryptedBackupError, "authentication-failed"):
                ENCRYPTED.decrypt_member(envelope, key, self.run_id, "database.synthetic")

            wrong_key = ENCRYPTED.TestKey(key.path, os.urandom(32), "test-wrong-key")
            with self.assertRaisesRegex(ENCRYPTED.LocalEncryptedBackupError, "authentication-failed"):
                ENCRYPTED.decrypt_member(envelope, wrong_key, self.run_id, "object.synthetic")

            damaged = bytearray(envelope)
            damaged[-1] ^= 0x01
            with self.assertRaisesRegex(ENCRYPTED.LocalEncryptedBackupError, "authentication-failed"):
                ENCRYPTED.decrypt_member(bytes(damaged), key, self.run_id, "object.synthetic")
            key_path = key.path

        self.assertFalse(key_path.exists())

    def test_bad_complete_marker_keeps_freeze_blocked_and_discards_backup(self) -> None:
        original_list = ENCRYPTED.list_complete_backups

        def corrupt_marker(repository: Path, run_id: str) -> list[dict[str, object]]:
            completed = original_list(repository, run_id)
            marker = completed[0]["path"] / ".complete"
            marker.chmod(0o600)
            marker.write_bytes(b"corrupt\n")
            return completed

        with mock.patch.object(ENCRYPTED, "list_complete_backups", side_effect=corrupt_marker):
            with self.assertRaisesRegex(FREEZE.BackupFreezeError, "complete-backup-not-verified"):
                self._create()

        self.assertEqual(self.freeze.status().phase, "frozen")
        self.assertFalse(self.freeze.status().accepting_writes)
        self.assertEqual(list(self.repository.iterdir()), [])
        self.assertFalse(list(self.root.glob("**/.backup-key-*")))

    def test_missing_complete_marker_keeps_freeze_blocked_and_discards_backup(self) -> None:
        original_list = ENCRYPTED.list_complete_backups

        def remove_marker(repository: Path, run_id: str) -> list[dict[str, object]]:
            completed = original_list(repository, run_id)
            (completed[0]["path"] / ".complete").unlink()
            return []

        with mock.patch.object(ENCRYPTED, "list_complete_backups", side_effect=remove_marker):
            with self.assertRaisesRegex(ENCRYPTED.LocalEncryptedBackupError, "complete-backup-not-found"):
                self._create()

        self.assertEqual(self.freeze.status().phase, "frozen")
        self.assertFalse(self.freeze.status().accepting_writes)
        self.assertEqual(list(self.repository.iterdir()), [])
        self.assertFalse(list(self.root.glob("**/.backup-key-*")))

    def test_foreign_snapshot_and_invalid_inputs_fail_before_publication(self) -> None:
        foreign = FREEZE.LocalBackupFreeze(fixture_run_id()[:-4] + "-other")
        with self.assertRaisesRegex(ENCRYPTED.LocalEncryptedBackupError, "snapshot-run-id-mismatch"):
            ENCRYPTED.create_encrypted_backup(
                foreign,
                self.snapshot,
                self.repository,
                self.run_id,
                "foreign-backup",
                "2026-11-09T00:00:00Z",
                self.members,
            )
        with self.assertRaisesRegex(ENCRYPTED.LocalEncryptedBackupError, "invalid-member-content"):
            ENCRYPTED.create_encrypted_backup(
                self.freeze,
                self.snapshot,
                self.repository,
                self.run_id,
                "empty-member",
                "2026-11-09T00:00:00Z",
                {"empty.synthetic": b""},
            )
        with self.assertRaisesRegex(ENCRYPTED.LocalEncryptedBackupError, "snapshot-run-id-mismatch"):
            ENCRYPTED.attempt_encrypted_backup(
                foreign,
                self.snapshot,
                self.repository,
                self.run_id,
                "foreign-run-attempt",
                "2026-11-09T00:00:00Z",
                self.members,
            )
        with self.assertRaisesRegex(ENCRYPTED.LocalEncryptedBackupError, "invalid-backup-id"):
            self._attempt("../foreign")
        self.assertEqual(list(self.repository.iterdir()), [])
        self.assertEqual(self.freeze.status().phase, "frozen")
        self.assertEqual(self.freeze.failure_alerts, ())

    def test_member_tamper_after_repository_check_prevents_unfreeze(self) -> None:
        original_list = ENCRYPTED.list_complete_backups

        def tamper_member(repository: Path, run_id: str) -> list[dict[str, object]]:
            completed = original_list(repository, run_id)
            member_path = completed[0]["path"] / "object.synthetic"
            member_path.chmod(0o600)
            member_path.write_bytes(member_path.read_bytes()[:-1] + b"X")
            return completed

        with mock.patch.object(ENCRYPTED, "list_complete_backups", side_effect=tamper_member):
            with self.assertRaisesRegex(ENCRYPTED.LocalEncryptedBackupError, "authentication-failed"):
                self._create("tampered-backup")

        self.assertEqual(self.freeze.status().phase, "frozen")
        self.assertEqual(list(self.repository.iterdir()), [])
        self.assertFalse(list(self.root.glob("**/.backup-key-*")))

    def test_readback_mismatch_keeps_freeze_blocked_and_discards_backup(self) -> None:
        with mock.patch.object(ENCRYPTED, "decrypt_member", return_value=b"wrong synthetic bytes"):
            with self.assertRaisesRegex(ENCRYPTED.LocalEncryptedBackupError, "member-readback-mismatch"):
                self._create("readback-mismatch")

        self.assertEqual(self.freeze.status().phase, "frozen")
        self.assertFalse(self.freeze.status().accepting_writes)
        self.assertEqual(list(self.repository.iterdir()), [])
        self.assertFalse(list(self.root.glob("**/.backup-key-*")))

    def test_failure_before_publish_recovers_admission_and_records_one_redacted_alert(self) -> None:
        secret_marker = "synthetic-secret-must-not-be-recorded"
        with mock.patch.object(
            ENCRYPTED,
            "encrypt_member",
            side_effect=ENCRYPTED.LocalEncryptedBackupError(secret_marker),
        ):
            alert = self._attempt("failed-before-publish")

        self.assertIsInstance(alert, FREEZE.BackupFailureAlert)
        self.assertEqual(
            alert,
            FREEZE.BackupFailureAlert(
                self.run_id, "failed-before-publish", FREEZE.BACKUP_FAILURE_REASON
            ),
        )
        self.assertNotIn(secret_marker, repr(alert))
        self.assertEqual(self.freeze.failure_alerts, (alert,))
        status = self.freeze.status()
        self.assertEqual(status.phase, "recovered-after-failure")
        self.assertTrue(status.accepting_writes)
        self.assertTrue(status.accepting_janitor)
        self.assertTrue(status.listener_open)
        self.assertTrue(status.writer_pool_open)
        self.assertEqual(list(self.repository.iterdir()), [])

        write = self.freeze.begin_write("attempt-after-failure")
        self.assertEqual(self.freeze.commit_write(write), 2)
        janitor = self.freeze.begin_janitor_operation()
        self.freeze.finish_janitor_operation(janitor)
        self.assertEqual(self.freeze.failure_alerts, (alert,))

    def test_post_publish_failure_cleans_only_current_attempt_and_isolates_run_ids(self) -> None:
        neighbor = REPOSITORY.publish_backup(
            self.repository,
            self.run_id,
            "completed-neighbor",
            "daily",
            "2026-11-09T00:00:00Z",
            self.snapshot.db_watermark,
            "synthetic-v1",
            "test-neighbor-key",
            {"neighbor.synthetic": b"completed synthetic neighbor"},
        )

        other_run_id = f"{self.run_id[:45].rstrip('-')}-b"
        other_root = self.root / "other-root"
        other_root.mkdir(mode=0o700)
        other_repository = REPOSITORY.create_repository(other_root, other_run_id)
        other_freeze = FREEZE.LocalBackupFreeze(other_run_id)
        other_write = other_freeze.begin_write("attempt-b")
        other_freeze.commit_write(other_write)
        other_snapshot = other_freeze.freeze(LOGICAL_ONE_GIB)
        other_result = ENCRYPTED.create_encrypted_backup(
            other_freeze,
            other_snapshot,
            other_repository,
            other_run_id,
            "other-complete",
            "2026-11-09T00:00:00Z",
            {"other.synthetic": b"other RUN_ID completed backup"},
        )
        other_alerts_before = other_freeze.failure_alerts

        # A same-ID completed backup belongs to an earlier attempt and must be preserved.
        with self.assertRaisesRegex(ENCRYPTED.LocalEncryptedBackupError, "backup-id-already-exists"):
            self._attempt("completed-neighbor")
        self.assertTrue(neighbor.exists())
        self.assertEqual(self.freeze.status().phase, "frozen")
        self.assertEqual(self.freeze.failure_alerts, ())

        original_publish = ENCRYPTED.publish_backup

        def publish_then_fail(*args: object, **kwargs: object) -> Path:
            published = original_publish(*args, **kwargs)
            raise ENCRYPTED.LocalEncryptedBackupError("verification-failed-with-private-detail")

        with mock.patch.object(ENCRYPTED, "publish_backup", side_effect=publish_then_fail):
            alert = self._attempt("failed-after-publish")

        self.assertIsInstance(alert, FREEZE.BackupFailureAlert)
        self.assertEqual(self.freeze.failure_alerts, (alert,))
        self.assertEqual(
            [item["manifest"]["backup_id"] for item in REPOSITORY.list_complete_backups(self.repository, self.run_id)],
            ["completed-neighbor"],
        )
        self.assertTrue(neighbor.exists())
        self.assertEqual(self.freeze.status().phase, "recovered-after-failure")
        self.assertFalse((self.repository / "failed-after-publish").exists())
        self.assertEqual(other_freeze.status().phase, "complete")
        self.assertEqual(other_freeze.failure_alerts, other_alerts_before)
        self.assertTrue(other_result.path.exists())
        self.assertEqual(
            [item["manifest"]["backup_id"] for item in REPOSITORY.list_complete_backups(other_repository, other_run_id)],
            ["other-complete"],
        )

    def test_partial_cleanup_failure_keeps_fixture_frozen_without_alert(self) -> None:
        def leave_partial(*args: object, **kwargs: object) -> Path:
            target = self.repository / "cleanup-fails"
            target.mkdir(mode=0o700)
            (target / ".complete").write_text("incomplete\n", encoding="ascii")
            return target

        with (
            mock.patch.object(ENCRYPTED, "publish_backup", side_effect=leave_partial),
            mock.patch.object(ENCRYPTED, "_remove_partial_backup"),
            mock.patch.object(FREEZE.shutil, "rmtree", side_effect=PermissionError("injected cleanup failure")),
        ):
            with self.assertRaisesRegex(FREEZE.BackupFreezeError, "partial-backup-cleanup-failed"):
                self._attempt("cleanup-fails")

        self.assertTrue((self.repository / "cleanup-fails" / ".complete").exists())
        self.assertEqual(self.freeze.status().phase, "frozen")
        self.assertFalse(self.freeze.status().accepting_writes)
        self.assertFalse(self.freeze.status().accepting_janitor)
        self.assertEqual(self.freeze.failure_alerts, ())


if __name__ == "__main__":
    unittest.main(verbosity=2)

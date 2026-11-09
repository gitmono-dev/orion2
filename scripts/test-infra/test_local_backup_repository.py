#!/usr/bin/env python3
"""Offline fixtures for the local-only backup repository protocol."""

from __future__ import annotations

import hashlib
import importlib.util
import json
import sys
import tempfile
import unittest
from datetime import datetime, timedelta, timezone
from pathlib import Path


SCRIPT_DIR = Path(__file__).resolve().parent
MODULE_PATH = SCRIPT_DIR / "local_backup_repository.py"
sys.dont_write_bytecode = True
SPEC = importlib.util.spec_from_file_location("local_backup_repository", MODULE_PATH)
if SPEC is None or SPEC.loader is None:
    raise RuntimeError("local backup repository module is missing")
BACKUP = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(BACKUP)


class LocalBackupRepositoryTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temporary = tempfile.TemporaryDirectory(prefix="orion2-backup-repository-")
        self.base = Path(self.temporary.name)
        self.run_id = "prd-32-fixture"
        self.repository = BACKUP.create_repository(self.base, self.run_id)
        self.members = {
            "database.dump": b"synthetic database member\n",
            "objects.index": b"synthetic object index\n",
        }

    def tearDown(self) -> None:
        self.temporary.cleanup()

    @staticmethod
    def timestamp(day: int, hour: int = 0) -> str:
        value = datetime(2026, 1, 1, hour, tzinfo=timezone.utc) + timedelta(days=day)
        return value.strftime("%Y-%m-%dT%H:%M:%SZ")

    def publish(
        self,
        backup_id: str = "daily-001",
        *,
        cadence: str = "daily",
        day: int = 0,
        key_id: str = "key-001",
        members: dict[str, bytes] | None = None,
        **updates: object,
    ) -> Path:
        payloads = self.members if members is None else members
        total = sum(len(content) for content in payloads.values())
        return BACKUP.publish_backup(
            self.repository,
            self.run_id,
            backup_id,
            cadence,
            self.timestamp(day),
            42 + day,
            "schema-v2",
            key_id,
            payloads,
            available_bytes=total + BACKUP.RESERVE_BYTES,
            **updates,
        )

    @staticmethod
    def rewrite_manifest(directory: Path, update) -> None:
        manifest_path = directory / "manifest.json"
        manifest_path.chmod(0o600)
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        update(manifest)
        content = BACKUP._manifest_bytes(manifest)
        manifest_path.write_bytes(content)
        manifest_path.chmod(0o400)
        marker = directory / ".complete"
        marker.chmod(0o600)
        marker.write_text(hashlib.sha256(content).hexdigest() + "\n", encoding="ascii")
        marker.chmod(0o400)

    def test_run_ids_have_distinct_roots_and_cross_run_read_is_rejected(self) -> None:
        other = BACKUP.create_repository(self.base, "prd-32-other")
        self.assertNotEqual(self.repository, other)
        self.publish()
        with self.assertRaisesRegex(BACKUP.BackupRepositoryError, "run-id-mismatch"):
            BACKUP.list_complete_backups(self.repository, "prd-32-other")

    def test_invalid_run_id_and_symlink_root_are_rejected(self) -> None:
        with self.assertRaisesRegex(BACKUP.BackupRepositoryError, "invalid-run-id"):
            BACKUP.create_repository(self.base, "../outside")
        link = self.base.parent / f"{self.base.name}-link"
        link.symlink_to(self.base, target_is_directory=True)
        try:
            with self.assertRaisesRegex(BACKUP.BackupRepositoryError, "invalid-test-root"):
                BACKUP.create_repository(link, "prd-32-link")
        finally:
            link.unlink()

    def test_manifest_and_complete_marker_match_exact_content(self) -> None:
        directory = self.publish()
        records = BACKUP.list_complete_backups(self.repository, self.run_id)
        self.assertEqual(len(records), 1)
        manifest = records[0]["manifest"]
        self.assertEqual(set(manifest), BACKUP.MANIFEST_FIELDS)
        self.assertEqual(manifest["schema"], BACKUP.SCHEMA)
        self.assertEqual(manifest["run_id"], self.run_id)
        self.assertEqual([entry["name"] for entry in manifest["members"]], sorted(self.members))
        content = (directory / "manifest.json").read_bytes()
        self.assertEqual(
            (directory / ".complete").read_bytes(),
            hashlib.sha256(content).hexdigest().encode() + b"\n",
        )

    def test_interruption_before_complete_leaves_no_visible_result(self) -> None:
        total = sum(len(content) for content in self.members.values())
        with self.assertRaisesRegex(BACKUP.BackupRepositoryError, "injected-before-complete"):
            BACKUP.publish_backup(
                self.repository,
                self.run_id,
                "daily-interrupted",
                "daily",
                self.timestamp(0),
                1,
                "schema-v2",
                "key-001",
                self.members,
                available_bytes=total + BACKUP.RESERVE_BYTES,
                _inject_failure_before_complete=True,
            )
        self.assertFalse((self.repository / "daily-interrupted").exists())
        self.assertEqual(BACKUP.list_complete_backups(self.repository, self.run_id), [])

    def test_incomplete_directory_is_invisible_and_not_pruned(self) -> None:
        self.publish()
        partial = self.repository / "daily-partial"
        partial.mkdir(mode=0o700)
        (partial / "database.dump").write_bytes(b"partial")
        visible = BACKUP.list_complete_backups(self.repository, self.run_id)
        self.assertEqual([item["manifest"]["backup_id"] for item in visible], ["daily-001"])
        self.assertEqual(BACKUP.prune_backups(self.repository, self.run_id), [])
        self.assertTrue(partial.exists())

    def test_existing_backup_is_never_overwritten(self) -> None:
        directory = self.publish()
        with self.assertRaisesRegex(BACKUP.BackupRepositoryError, "backup-exists-or-unavailable"):
            self.publish(members={"database.dump": b"replacement"})
        self.assertEqual((directory / "database.dump").read_bytes(), self.members["database.dump"])

    def test_checksum_tampering_fails_closed(self) -> None:
        directory = self.publish()
        member = directory / "database.dump"
        member.chmod(0o600)
        member.write_bytes(b"corrupt member")
        member.chmod(0o400)
        with self.assertRaisesRegex(BACKUP.BackupRepositoryError, "member-checksum-mismatch"):
            BACKUP.list_complete_backups(self.repository, self.run_id)

    def test_marker_tampering_fails_closed(self) -> None:
        directory = self.publish()
        marker = directory / ".complete"
        marker.chmod(0o600)
        marker.write_text("0" * 64 + "\n", encoding="ascii")
        marker.chmod(0o400)
        with self.assertRaisesRegex(BACKUP.BackupRepositoryError, "complete-marker-mismatch"):
            BACKUP.list_complete_backups(self.repository, self.run_id)

    def test_extra_member_fails_closed(self) -> None:
        directory = self.publish()
        (directory / "unexpected").write_bytes(b"extra")
        with self.assertRaisesRegex(BACKUP.BackupRepositoryError, "backup-member-set-mismatch"):
            BACKUP.list_complete_backups(self.repository, self.run_id)

    def test_member_symlink_fails_closed(self) -> None:
        directory = self.publish()
        member = directory / "database.dump"
        member.chmod(0o600)
        member.unlink()
        external = self.base / "outside"
        external.write_bytes(b"outside data")
        member.symlink_to(external)
        with self.assertRaisesRegex(BACKUP.BackupRepositoryError, "invalid-backup-member"):
            BACKUP.list_complete_backups(self.repository, self.run_id)

    def test_manifest_extra_field_fails_closed(self) -> None:
        directory = self.publish()
        self.rewrite_manifest(directory, lambda manifest: manifest.update({"unexpected": True}))
        with self.assertRaisesRegex(BACKUP.BackupRepositoryError, "invalid-manifest-fields"):
            BACKUP.list_complete_backups(self.repository, self.run_id)

    def test_manifest_identity_cadence_and_member_set_fail_closed(self) -> None:
        directory = self.publish()
        invalid_updates = (
            lambda manifest: manifest.update({"run_id": "another-run"}),
            lambda manifest: manifest.update({"backup_id": "another-backup"}),
            lambda manifest: manifest.update({"cadence": "monthly"}),
            lambda manifest: manifest["members"][0].update({"name": "../escape"}),
            lambda manifest: manifest["members"].append(dict(manifest["members"][0])),
        )
        for index, update in enumerate(invalid_updates):
            self.rewrite_manifest(directory, update)
            with self.assertRaises(BACKUP.BackupRepositoryError):
                BACKUP.list_complete_backups(self.repository, self.run_id)
            directory = self.publish(backup_id=f"daily-repaired-{index}")

    def test_duplicate_json_field_fails_closed(self) -> None:
        directory = self.publish()
        manifest = directory / "manifest.json"
        manifest.chmod(0o600)
        content = manifest.read_bytes()
        manifest.write_bytes(content[:-2] + b',"schema":"duplicate"}\n')
        manifest.chmod(0o400)
        marker = directory / ".complete"
        marker.chmod(0o600)
        marker.write_text(hashlib.sha256(manifest.read_bytes()).hexdigest() + "\n", encoding="ascii")
        marker.chmod(0o400)
        with self.assertRaisesRegex(BACKUP.BackupRepositoryError, "duplicate-manifest-key"):
            BACKUP.list_complete_backups(self.repository, self.run_id)

    def test_capacity_requires_members_plus_two_gib_reserve(self) -> None:
        total = sum(len(content) for content in self.members.values())
        with self.assertRaisesRegex(BACKUP.BackupRepositoryError, "insufficient-capacity"):
            BACKUP.publish_backup(
                self.repository,
                self.run_id,
                "daily-low-capacity",
                "daily",
                self.timestamp(0),
                1,
                "schema-v2",
                "key-001",
                self.members,
                available_bytes=total + BACKUP.RESERVE_BYTES - 1,
            )
        self.assertEqual(BACKUP.list_complete_backups(self.repository, self.run_id), [])
        directory = self.publish(backup_id="daily-exact-capacity")
        self.assertTrue((directory / ".complete").is_file())

    def test_invalid_members_and_capacity_types_are_rejected(self) -> None:
        with self.assertRaisesRegex(BACKUP.BackupRepositoryError, "invalid-member-name"):
            self.publish(members={"../escape": b"x"})
        with self.assertRaisesRegex(BACKUP.BackupRepositoryError, "invalid-member-content"):
            self.publish(members={"empty.dump": b""})
        with self.assertRaisesRegex(BACKUP.BackupRepositoryError, "invalid-capacity"):
            BACKUP.require_capacity(1, True)

    def test_retention_keeps_seven_daily_and_four_weekly_and_only_prunes_own_run(self) -> None:
        for day in range(8):
            self.publish(f"daily-{day:03}", day=day, key_id="key-expired" if day == 0 else "key-current")
        for day in range(5):
            self.publish(
                f"weekly-{day:03}",
                cadence="weekly",
                day=day,
                key_id="key-expired" if day == 0 else "key-current",
            )
        partial = self.repository / "weekly-partial"
        partial.mkdir(mode=0o700)
        other = BACKUP.create_repository(self.base, "prd-32-other")
        other_backup = self.publish_other(other)

        removed = BACKUP.prune_backups(self.repository, self.run_id)
        remaining = BACKUP.list_complete_backups(self.repository, self.run_id)
        daily = [item for item in remaining if item["manifest"]["cadence"] == "daily"]
        weekly = [item for item in remaining if item["manifest"]["cadence"] == "weekly"]
        self.assertEqual(len(daily), 7)
        self.assertEqual(len(weekly), 4)
        self.assertEqual(removed, ["daily-000", "weekly-000"])
        self.assertTrue(partial.exists())
        self.assertTrue((other_backup / ".complete").is_file())
        self.assertEqual(BACKUP.retained_key_ids(self.repository, self.run_id), {"key-current"})
        self.assertEqual(BACKUP.retained_key_ids(other, "prd-32-other"), {"key-foreign"})

    def publish_other(self, repository: Path) -> Path:
        total = sum(len(content) for content in self.members.values())
        return BACKUP.publish_backup(
            repository,
            "prd-32-other",
            "daily-foreign",
            "daily",
            self.timestamp(0),
            7,
            "schema-v2",
            "key-foreign",
            self.members,
            available_bytes=total + BACKUP.RESERVE_BYTES,
        )

    def test_corrupt_backup_prevents_any_retention_deletion(self) -> None:
        older = self.publish("daily-000", day=0)
        newer = self.publish("daily-001", day=1)
        member = newer / "objects.index"
        member.chmod(0o600)
        member.write_bytes(b"invalid")
        member.chmod(0o400)
        with self.assertRaisesRegex(BACKUP.BackupRepositoryError, "member-checksum-mismatch"):
            BACKUP.prune_backups(self.repository, self.run_id)
        self.assertTrue(older.exists())
        self.assertTrue(newer.exists())


if __name__ == "__main__":
    suite = unittest.defaultTestLoader.loadTestsFromTestCase(LocalBackupRepositoryTests)
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    print(f"local backup repository fixtures: {result.testsRun} tests")
    raise SystemExit(not result.wasSuccessful())

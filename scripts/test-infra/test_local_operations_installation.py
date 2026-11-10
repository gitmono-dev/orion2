#!/usr/bin/env python3
"""Offline fixtures for local operations fixture installation semantics."""

from __future__ import annotations

import hashlib
import json
import os
from pathlib import Path
import shutil
import stat
import sys
import tempfile
import unittest
from unittest import mock


sys.dont_write_bytecode = True
SCRIPT_DIR = Path(__file__).resolve().parent
REPO_ROOT = SCRIPT_DIR.parents[1]
sys.path.insert(0, str(SCRIPT_DIR))

from local_operations_installation import (
    SCHEMA,
    OperationsInstallError,
    install_operations_fixture,
)
import local_operations_installation as installation_module
from local_operations_manifests import (
    OPERATIONS_MEMBERS,
    create_operations_manifest,
    verify_operations_manifest,
)


class LocalOperationsInstallationTests(unittest.TestCase):
    def setUp(self) -> None:
        self.run_id = "prd-79-fixture-a"
        self.source_temp = tempfile.TemporaryDirectory(prefix="orion2-prd-79-source-")
        self.source_root = Path(self.source_temp.name).resolve()
        self.output_temp = tempfile.TemporaryDirectory(prefix="orion2-prd-79-output-")
        self.output_root = Path(self.output_temp.name).resolve()
        self.scratch_root = self.output_root / "installations"
        self.scratch_root.mkdir(mode=0o700)
        self.manifest_root = self.output_root / "manifests"
        self.manifest_root.mkdir(mode=0o700)
        self._copy_sources(REPO_ROOT, self.source_root)
        self.manifest = self._create_manifest(self.source_root, self.manifest_root)

    def tearDown(self) -> None:
        for root in (self.output_root,):
            for current, directories, files in os.walk(root, topdown=False, followlinks=False):
                current_path = Path(current)
                for name in files:
                    path = current_path / name
                    if path.is_symlink():
                        path.unlink(missing_ok=True)
                    else:
                        path.chmod(0o600)
                for name in directories:
                    path = current_path / name
                    if path.is_symlink():
                        path.unlink(missing_ok=True)
                    else:
                        path.chmod(0o700)
                current_path.chmod(0o700)
        self.output_temp.cleanup()
        self.source_temp.cleanup()

    @staticmethod
    def _copy_sources(source: Path, destination: Path) -> None:
        for relative in OPERATIONS_MEMBERS:
            target = destination / relative
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(source / relative, target)
            target.chmod(0o644)

    def _create_manifest(self, source: Path, output: Path) -> Path:
        return create_operations_manifest(source, self.run_id, output)

    def install(self, source: Path | None = None, manifest: Path | None = None):
        tool_path = Path(installation_module.__file__).absolute()
        expected_tool_sha256 = hashlib.sha256(tool_path.read_bytes()).hexdigest()
        return install_operations_fixture(
            self.source_root if source is None else source,
            self.manifest if manifest is None else manifest,
            self.run_id,
            self.scratch_root,
            expected_tool_sha256=expected_tool_sha256,
        )

    def test_install_copies_exact_verified_members_into_readonly_version(self) -> None:
        installed = self.install()
        record_path = installed.path / self.run_id / "operations-release.json"
        record = json.loads(record_path.read_text(encoding="ascii"))

        self.assertEqual(record["schema"], SCHEMA)
        self.assertEqual(record["run_id"], self.run_id)
        self.assertEqual(record["install_id"], installed.install_id)
        self.assertEqual(record["manifest_sha256"], installed.manifest_sha256)
        self.assertEqual(record["install_tool_sha256"], installed.install_tool_sha256)
        self.assertEqual(record["current_target"], f"versions/{installed.install_id}")
        self.assertEqual(
            verify_operations_manifest(self.source_root, self.run_id, self.manifest),
            installed.manifest_sha256,
        )
        self.assertEqual(
            [member["path"] for member in record["members"]], list(OPERATIONS_MEMBERS)
        )
        for relative in OPERATIONS_MEMBERS:
            source = self.source_root / relative
            destination = installed.path / relative
            self.assertEqual(destination.read_bytes(), source.read_bytes())
            self.assertEqual(stat.S_IMODE(destination.stat().st_mode), 0o444)
        self.assertEqual(stat.S_IMODE(installed.path.stat().st_mode), 0o555)
        self.assertEqual(stat.S_IMODE(record_path.stat().st_mode), 0o444)

    def test_ops_env_contains_only_local_paths_and_manifest_identity(self) -> None:
        installed = self.install()
        content = (installed.path / "ops.env").read_text(encoding="utf-8")

        self.assertEqual(
            content,
            f"ORION_OPERATIONS_CURRENT={installed.current}\n"
            f"ORION_OPERATIONS_INSTALL={installed.path}\n"
            f"ORION_OPERATIONS_MANIFEST_SHA256={installed.manifest_sha256}\n",
        )
        self.assertNotIn("TOKEN", content)
        self.assertNotIn("SECRET", content)
        self.assertEqual(stat.S_IMODE((installed.path / "ops.env").stat().st_mode), 0o444)

    def test_current_is_a_relative_same_filesystem_symlink_to_verified_install(self) -> None:
        installed = self.install()
        target = os.readlink(installed.current)

        self.assertEqual(target, f"versions/{installed.install_id}")
        self.assertFalse(Path(target).is_absolute())
        self.assertEqual(installed.current.resolve(strict=True), installed.path)
        self.assertEqual(installed.current.parent.stat().st_dev, installed.path.parent.stat().st_dev)
        self.assertTrue(installed.path.is_relative_to(self.scratch_root))

    def test_repeated_install_reuses_the_immutable_version(self) -> None:
        first = self.install()
        before = (first.path / self.run_id / "operations-release.json").read_bytes()

        second = self.install()

        self.assertEqual(second.install_id, first.install_id)
        self.assertEqual(second.path, first.path)
        self.assertEqual((second.path / self.run_id / "operations-release.json").read_bytes(), before)
        self.assertEqual(second.current.resolve(strict=True), second.path)

    def test_changed_source_is_rejected_before_current_switch(self) -> None:
        first = self.install()
        prior_target = os.readlink(first.current)
        prior_record = (first.path / self.run_id / "operations-release.json").read_bytes()
        (self.source_root / OPERATIONS_MEMBERS[0]).write_bytes(b"changed source\n")

        with self.assertRaisesRegex(OperationsInstallError, "operations-member-integrity-mismatch"):
            self.install()

        self.assertEqual(os.readlink(first.current), prior_target)
        self.assertEqual((first.path / self.run_id / "operations-release.json").read_bytes(), prior_record)

    def test_symlink_source_is_rejected_before_copy(self) -> None:
        outside = self.output_root / "outside.py"
        outside.write_bytes((self.source_root / OPERATIONS_MEMBERS[0]).read_bytes())
        member = self.source_root / OPERATIONS_MEMBERS[0]
        member.unlink()
        member.symlink_to(outside)

        with self.assertRaisesRegex(OperationsInstallError, "symlink-operations-member"):
            self.install()

        self.assertFalse((self.scratch_root / self.run_id / "current").exists())

    def test_switch_failure_preserves_old_current_and_record(self) -> None:
        first = self.install()
        old_target = os.readlink(first.current)
        old_record = (first.path / self.run_id / "operations-release.json").read_bytes()
        alternate_root = self.output_root / "alternate-source"
        alternate_root.mkdir()
        self._copy_sources(REPO_ROOT, alternate_root)
        (alternate_root / OPERATIONS_MEMBERS[0]).write_bytes(b"alternate fixture source\n")
        alternate_manifest_root = self.output_root / "alternate-manifests"
        alternate_manifest_root.mkdir(mode=0o700)
        alternate_manifest = self._create_manifest(alternate_root, alternate_manifest_root)

        replace_current = installation_module._replace_current
        attempts = 0

        def fail_new_target_once(run_root: Path, current: Path, target: str) -> None:
            nonlocal attempts
            attempts += 1
            if target != old_target:
                raise OSError("injected")
            replace_current(run_root, current, target)

        with mock.patch(
            "local_operations_installation._replace_current", side_effect=fail_new_target_once
        ):
            with self.assertRaisesRegex(OperationsInstallError, "current-switch-failed"):
                self.install(alternate_root, alternate_manifest)

        self.assertEqual(os.readlink(first.current), old_target)
        self.assertEqual((first.path / self.run_id / "operations-release.json").read_bytes(), old_record)
        self.assertEqual(attempts, 2)

    def test_previous_installation_can_be_selected_for_local_rollback(self) -> None:
        first = self.install()
        alternate_root = self.output_root / "alternate-source"
        alternate_root.mkdir()
        self._copy_sources(REPO_ROOT, alternate_root)
        (alternate_root / OPERATIONS_MEMBERS[0]).write_bytes(b"alternate fixture source\n")
        alternate_manifest_root = self.output_root / "alternate-manifests"
        alternate_manifest_root.mkdir(mode=0o700)
        alternate_manifest = self._create_manifest(alternate_root, alternate_manifest_root)

        second = self.install(alternate_root, alternate_manifest)
        rolled_back = self.install()

        self.assertNotEqual(second.install_id, first.install_id)
        self.assertEqual(rolled_back.install_id, first.install_id)
        self.assertEqual(rolled_back.current.resolve(strict=True), first.path)

    def test_non_symlink_current_path_is_rejected(self) -> None:
        installed = self.install()
        installed.current.unlink()
        installed.current.write_text("not a symlink", encoding="utf-8")

        with self.assertRaisesRegex(OperationsInstallError, "invalid-current-link"):
            self.install()

    def test_wrong_run_id_manifest_is_rejected(self) -> None:
        other_root = self.output_root / "wrong-run-manifests"
        other_root.mkdir(mode=0o700)
        other_manifest = create_operations_manifest(self.source_root, "prd-79-other", other_root)

        with self.assertRaisesRegex(OperationsInstallError, "run-id-manifest-scope-mismatch"):
            self.install(self.source_root, other_manifest)


if __name__ == "__main__":
    unittest.main(verbosity=2)

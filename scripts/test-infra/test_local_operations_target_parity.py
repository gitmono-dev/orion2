#!/usr/bin/env python3
"""Verify one local operations manifest installs consistently into two roots."""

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


sys.dont_write_bytecode = True
SCRIPT_DIR = Path(__file__).resolve().parent
REPO_ROOT = SCRIPT_DIR.parents[1]
sys.path.insert(0, str(SCRIPT_DIR))

import local_operations_installation as installation_module
from local_operations_installation import install_operations_fixture
from local_operations_manifests import OPERATIONS_MEMBERS, create_operations_manifest


class LocalOperationsTargetParityTests(unittest.TestCase):
    def setUp(self) -> None:
        self.run_id = "prd-49-target-parity"
        self.source_temp = tempfile.TemporaryDirectory(prefix="orion2-prd-49-source-")
        self.source_root = Path(self.source_temp.name).resolve()
        self.output_temp = tempfile.TemporaryDirectory(prefix="orion2-prd-49-output-")
        self.output_root = Path(self.output_temp.name).resolve()
        self.manifest_root = self.output_root / "manifests"
        self.manifest_root.mkdir(mode=0o700)
        self.target_a = self.output_root / "target-a"
        self.target_b = self.output_root / "target-b"
        self.target_a.mkdir(mode=0o700)
        self.target_b.mkdir(mode=0o700)
        self._copy_sources(REPO_ROOT, self.source_root)
        self.manifest = create_operations_manifest(
            self.source_root, self.run_id, self.manifest_root
        )
        tool_path = Path(installation_module.__file__).absolute()
        self.install_tool_sha256 = hashlib.sha256(tool_path.read_bytes()).hexdigest()
        self.installed_a = self._install(self.target_a)
        self.installed_b = self._install(self.target_b)

    def tearDown(self) -> None:
        for current, directories, files in os.walk(
            self.output_root, topdown=False, followlinks=False
        ):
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

    def _install(self, target_root: Path):
        return install_operations_fixture(
            self.source_root,
            self.manifest,
            self.run_id,
            target_root,
            expected_tool_sha256=self.install_tool_sha256,
        )

    @staticmethod
    def _snapshot(root: Path) -> tuple[tuple[object, ...], ...]:
        snapshot: list[tuple[object, ...]] = []
        for path in sorted(root.rglob("*")):
            relative = path.relative_to(root).as_posix()
            info = path.lstat()
            mode = stat.S_IMODE(info.st_mode)
            if stat.S_ISLNK(info.st_mode):
                snapshot.append((relative, "symlink", mode, os.readlink(path)))
            elif stat.S_ISDIR(info.st_mode):
                snapshot.append((relative, "directory", mode))
            elif stat.S_ISREG(info.st_mode):
                snapshot.append((relative, "file", mode, path.read_bytes()))
            else:
                snapshot.append((relative, "other", mode))
        return tuple(snapshot)

    @staticmethod
    def _record(installation) -> tuple[bytes, dict[str, object]]:
        path = installation.path / "prd-49-target-parity" / "operations-release.json"
        content = path.read_bytes()
        return content, json.loads(content.decode("ascii"))

    def test_same_manifest_produces_identical_record_and_member_bytes(self) -> None:
        record_a_bytes, record_a = self._record(self.installed_a)
        record_b_bytes, record_b = self._record(self.installed_b)

        self.assertEqual(record_a_bytes, record_b_bytes)
        self.assertEqual(record_a, record_b)
        self.assertEqual(record_a["run_id"], self.run_id)
        self.assertEqual(record_a["manifest_sha256"], self.installed_a.manifest_sha256)
        self.assertEqual(record_a["install_tool_sha256"], self.install_tool_sha256)
        self.assertEqual(record_a["install_id"], self.installed_a.install_id)
        self.assertEqual(self.installed_a.install_id, self.installed_b.install_id)
        self.assertEqual(
            [member["path"] for member in record_a["members"]], list(OPERATIONS_MEMBERS)
        )
        for relative in OPERATIONS_MEMBERS:
            member_a = self.installed_a.path / relative
            member_b = self.installed_b.path / relative
            self.assertEqual(member_a.read_bytes(), (self.source_root / relative).read_bytes())
            self.assertEqual(member_b.read_bytes(), (self.source_root / relative).read_bytes())
            self.assertEqual(member_a.read_bytes(), member_b.read_bytes())
            self.assertEqual(stat.S_IMODE(member_a.stat().st_mode), 0o444)
            self.assertEqual(stat.S_IMODE(member_b.stat().st_mode), 0o444)

    def test_current_and_ops_env_are_confined_to_each_target(self) -> None:
        for target_root, installation, other_root in (
            (self.target_a, self.installed_a, self.target_b),
            (self.target_b, self.installed_b, self.target_a),
        ):
            self.assertTrue(installation.current.is_symlink())
            self.assertEqual(os.readlink(installation.current), f"versions/{installation.install_id}")
            self.assertEqual(installation.current.resolve(strict=True), installation.path)
            self.assertTrue(installation.path.is_relative_to(target_root / self.run_id))
            self.assertFalse(installation.path.is_relative_to(other_root))

            expected_ops_env = (
                f"ORION_OPERATIONS_CURRENT={installation.current}\n"
                f"ORION_OPERATIONS_INSTALL={installation.path}\n"
                f"ORION_OPERATIONS_MANIFEST_SHA256={installation.manifest_sha256}\n"
            )
            ops_env = installation.path / "ops.env"
            self.assertEqual(ops_env.read_text(encoding="utf-8"), expected_ops_env)
            self.assertNotIn(str(other_root), expected_ops_env)
            self.assertEqual(stat.S_IMODE(ops_env.stat().st_mode), 0o444)

    def test_reinstalling_one_target_does_not_change_the_other(self) -> None:
        before_a = self._snapshot(self.target_a)
        before_b = self._snapshot(self.target_b)

        again_a = self._install(self.target_a)

        self.assertEqual(self._snapshot(self.target_a), before_a)
        self.assertEqual(self._snapshot(self.target_b), before_b)
        self.assertEqual(again_a.path, self.installed_a.path)
        self.assertEqual(again_a.current.resolve(strict=True), self.installed_a.path)


if __name__ == "__main__":
    unittest.main(verbosity=2)

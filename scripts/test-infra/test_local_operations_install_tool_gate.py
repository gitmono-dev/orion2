#!/usr/bin/env python3
"""Offline checks for the local operations installation tool source gate."""

from __future__ import annotations

import hashlib
import os
from pathlib import Path
import shutil
import stat
import subprocess
import sys
import tempfile
import unittest


sys.dont_write_bytecode = True
SCRIPT_DIR = Path(__file__).resolve().parent
REPO_ROOT = SCRIPT_DIR.parents[1]
sys.path.insert(0, str(SCRIPT_DIR))

import local_operations_installation as installation_module
from local_operations_installation import (
    OperationsInstallError,
    install_operations_fixture,
    verify_install_tool,
)
from local_operations_manifests import OPERATIONS_MEMBERS, create_operations_manifest


class LocalOperationsInstallToolGateTests(unittest.TestCase):
    def setUp(self) -> None:
        self.run_id = "prd-75-tool-gate"
        self.source_temp = tempfile.TemporaryDirectory(prefix="orion2-prd-75-source-")
        self.source_root = Path(self.source_temp.name).resolve()
        self.output_temp = tempfile.TemporaryDirectory(prefix="orion2-prd-75-output-")
        self.output_root = Path(self.output_temp.name).resolve()
        self.scratch_root = self.output_root / "installations"
        self.scratch_root.mkdir(mode=0o700)
        self.manifest_root = self.output_root / "manifests"
        self.manifest_root.mkdir(mode=0o700)
        for relative in OPERATIONS_MEMBERS:
            source = REPO_ROOT / relative
            destination = self.source_root / relative
            destination.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(source, destination)
        self.manifest = create_operations_manifest(
            self.source_root, self.run_id, self.manifest_root
        )

    def tearDown(self) -> None:
        for current, directories, files in os.walk(self.output_root, topdown=False, followlinks=False):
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
    def _tool_path() -> Path:
        return Path(installation_module.__file__).absolute()

    @classmethod
    def _tool_sha256(cls) -> str:
        return hashlib.sha256(cls._tool_path().read_bytes()).hexdigest()

    def _install(self, expected_sha256: str):
        return install_operations_fixture(
            self.source_root,
            self.manifest,
            self.run_id,
            self.scratch_root,
            expected_tool_sha256=expected_sha256,
        )

    @staticmethod
    def _snapshot(root: Path) -> tuple[tuple[object, ...], ...]:
        snapshot: list[tuple[object, ...]] = []
        for path in sorted(root.rglob("*")):
            relative = path.relative_to(root).as_posix()
            info = path.lstat()
            if stat.S_ISLNK(info.st_mode):
                snapshot.append((relative, "symlink", stat.S_IMODE(info.st_mode), os.readlink(path)))
            elif stat.S_ISDIR(info.st_mode):
                snapshot.append((relative, "directory", stat.S_IMODE(info.st_mode)))
            elif stat.S_ISREG(info.st_mode):
                snapshot.append((relative, "file", stat.S_IMODE(info.st_mode), path.read_bytes()))
            else:
                snapshot.append((relative, "other", stat.S_IMODE(info.st_mode)))
        return tuple(snapshot)

    def _check_only(self, entrypoint: Path, expected_sha256: str) -> subprocess.CompletedProcess[str]:
        environment = os.environ.copy()
        environment["PYTHONDONTWRITEBYTECODE"] = "1"
        return subprocess.run(
            [
                sys.executable,
                str(entrypoint),
                "--check-only",
                "--expected-sha256",
                expected_sha256,
            ],
            check=False,
            capture_output=True,
            cwd=self.output_root,
            env=environment,
            text=True,
        )

    def test_check_only_accepts_matching_caller_supplied_sha_without_state_changes(self) -> None:
        installed = self._install(self._tool_sha256())
        before = self._snapshot(self.output_root)

        result = self._check_only(self._tool_path(), installed.install_tool_sha256)

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, f"{installed.install_tool_sha256}\n")
        self.assertEqual(result.stderr, "")
        self.assertEqual(self._snapshot(self.output_root), before)
        self.assertEqual(verify_install_tool(installed.install_tool_sha256)[0], self._tool_path())

    def test_check_only_rejects_wrong_sha_without_state_changes(self) -> None:
        installed = self._install(self._tool_sha256())
        before = self._snapshot(self.output_root)

        result = self._check_only(self._tool_path(), "0" * 64)

        self.assertEqual(result.returncode, 2)
        self.assertEqual(result.stdout, "")
        self.assertIn("install-tool-sha256-mismatch", result.stderr)
        self.assertEqual(self._snapshot(self.output_root), before)
        self.assertTrue(installed.current.resolve(strict=True).is_relative_to(self.scratch_root))

    def test_check_only_rejects_symlinked_invocation_path(self) -> None:
        symlink = self.output_root / "local_operations_installation.py"
        symlink.symlink_to(self._tool_path())
        before = self._snapshot(self.output_root)

        result = self._check_only(symlink, self._tool_sha256())

        self.assertEqual(result.returncode, 2)
        self.assertEqual(result.stdout, "")
        self.assertIn("invalid-install-tool-path", result.stderr)
        self.assertEqual(self._snapshot(self.output_root), before)

    def test_invalid_expected_sha_is_rejected(self) -> None:
        with self.assertRaisesRegex(OperationsInstallError, "invalid-expected-install-tool-sha256"):
            verify_install_tool("not-a-sha256")

    def test_install_rejects_wrong_tool_sha_before_creating_run_root(self) -> None:
        with self.assertRaisesRegex(OperationsInstallError, "install-tool-sha256-mismatch"):
            self._install("0" * 64)

        self.assertFalse((self.scratch_root / self.run_id).exists())

    def test_install_uses_same_gate_and_records_actual_helper_identity(self) -> None:
        expected_sha256 = self._tool_sha256()

        installed = self._install(expected_sha256)
        record = (installed.path / self.run_id / "operations-release.json").read_text(
            encoding="ascii"
        )

        self.assertEqual(installed.install_tool_sha256, expected_sha256)
        self.assertIn(f'"install_tool_path":"{self._tool_path()}"', record)
        self.assertIn(f'"install_tool_sha256":"{expected_sha256}"', record)
        self.assertEqual(verify_install_tool(expected_sha256), (self._tool_path(), expected_sha256))


if __name__ == "__main__":
    unittest.main(verbosity=2)

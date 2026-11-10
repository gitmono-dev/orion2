#!/usr/bin/env python3
"""Verify local installation rejects invalid inputs before changing RUN_ID state."""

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
from local_operations_installation import (
    OperationsInstallError,
    install_operations_fixture,
)
from local_operations_manifests import OPERATIONS_MEMBERS, create_operations_manifest


class LocalOperationsInstallPrewriteTests(unittest.TestCase):
    def setUp(self) -> None:
        self.run_id = "prd-85-prewrite"
        self.source_temp = tempfile.TemporaryDirectory(prefix="orion2-prd-85-source-")
        self.source_root = Path(self.source_temp.name).resolve()
        self.output_temp = tempfile.TemporaryDirectory(prefix="orion2-prd-85-output-")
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
        self.install_tool_sha256 = self._tool_sha256()
        self.installed = self._install()
        self.assertTrue(self.installed.current.is_symlink())
        self.assertEqual(
            self.installed.current.resolve(strict=True), self.installed.path
        )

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
    def _tool_sha256() -> str:
        tool_path = Path(installation_module.__file__).absolute()
        return hashlib.sha256(tool_path.read_bytes()).hexdigest()

    def _install(self, expected_tool_sha256: str | None = None):
        return install_operations_fixture(
            self.source_root,
            self.manifest,
            self.run_id,
            self.scratch_root,
            expected_tool_sha256=(
                self.install_tool_sha256
                if expected_tool_sha256 is None
                else expected_tool_sha256
            ),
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

    def _assert_rejection_preserves_install(self, reason: str) -> None:
        before = self._snapshot(self.scratch_root)
        with self.assertRaisesRegex(OperationsInstallError, reason):
            self._install()
        self.assertEqual(self._snapshot(self.scratch_root), before)
        self.assertEqual(
            self.installed.current.resolve(strict=True), self.installed.path
        )
        record = self.installed.path / self.run_id / "operations-release.json"
        self.assertTrue(record.is_file())

    def test_wrong_tool_sha_is_rejected_without_changing_existing_install(self) -> None:
        self.install_tool_sha256 = "0" * 64
        self._assert_rejection_preserves_install("install-tool-sha256-mismatch")

    def test_invalid_manifest_envelope_is_rejected_without_changing_existing_install(self) -> None:
        self.manifest.write_text('{"unexpected":true}', encoding="ascii")
        self._assert_rejection_preserves_install("invalid-manifest-envelope")

    def test_manifest_digest_mismatch_is_rejected_without_changing_existing_install(self) -> None:
        envelope = json.loads(self.manifest.read_text(encoding="ascii"))
        envelope["manifest_sha256"] = "0" * 64
        self.manifest.write_text(
            json.dumps(envelope, sort_keys=True, separators=(",", ":")),
            encoding="ascii",
        )
        self._assert_rejection_preserves_install("manifest-digest-mismatch")

    def test_manifest_run_id_mismatch_is_rejected_without_changing_existing_install(self) -> None:
        envelope = json.loads(self.manifest.read_text(encoding="ascii"))
        envelope["manifest"]["run_id"] = "another-run-id"
        self.manifest.write_text(
            json.dumps(envelope, sort_keys=True, separators=(",", ":")),
            encoding="ascii",
        )
        self._assert_rejection_preserves_install("manifest-identity-mismatch")

    def test_changed_source_member_is_rejected_without_changing_existing_install(self) -> None:
        member = self.source_root / OPERATIONS_MEMBERS[0]
        member.write_bytes(member.read_bytes() + b"changed-after-manifest")
        self._assert_rejection_preserves_install("operations-member-integrity-mismatch")

    def test_missing_source_member_is_rejected_without_changing_existing_install(self) -> None:
        (self.source_root / OPERATIONS_MEMBERS[0]).unlink()
        self._assert_rejection_preserves_install("missing-operations-member")

    def test_symlink_source_member_is_rejected_without_changing_existing_install(self) -> None:
        member = self.source_root / OPERATIONS_MEMBERS[0]
        decoy = self.source_root / "untracked-decoy"
        decoy.write_text("fixture only", encoding="ascii")
        member.unlink()
        member.symlink_to(decoy)
        self._assert_rejection_preserves_install("symlink-operations-member")


if __name__ == "__main__":
    unittest.main(verbosity=2)

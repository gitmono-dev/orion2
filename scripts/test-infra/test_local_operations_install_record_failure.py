#!/usr/bin/env python3
"""Verify guarded record-write failures preserve local installation state."""

from __future__ import annotations

import hashlib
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

import local_operations_installation as installation_module
from local_install_fault_guard import (
    FAULT_ENV,
    create_fault_sentinel,
    fault_injection_authorized,
)
from local_operations_installation import (
    OperationsInstallError,
    install_operations_fixture,
)
from local_operations_manifests import (
    OPERATIONS_MEMBERS,
    create_operations_manifest,
    verify_operations_manifest,
)


class LocalOperationsInstallRecordFailureTests(unittest.TestCase):
    def setUp(self) -> None:
        self.run_id = "prd-80-record-failure"
        self.source_temp = tempfile.TemporaryDirectory(prefix="orion2-prd-80-source-")
        self.source_root = Path(self.source_temp.name).resolve()
        self.output_temp = tempfile.TemporaryDirectory(prefix="orion2-prd-80-output-")
        self.output_root = Path(self.output_temp.name).resolve()
        self.scratch_root = self.output_root / "installations"
        self.scratch_root.mkdir(mode=0o700)
        self.manifest_root = self.output_root / "manifests"
        self.manifest_root.mkdir(mode=0o700)
        self.fault_scratch_root = self.output_root / "fault-scratch"
        self.fault_scratch_root.mkdir(mode=0o700)
        self.fault_run_root = self.fault_scratch_root / self.run_id
        self.fault_environment = {FAULT_ENV: "1"}
        self._copy_sources(REPO_ROOT, self.source_root)
        self.manifest = create_operations_manifest(
            self.source_root, self.run_id, self.manifest_root
        )
        tool_path = Path(installation_module.__file__).absolute()
        self.install_tool_sha256 = hashlib.sha256(tool_path.read_bytes()).hexdigest()
        self.first = self._install(self.source_root, self.manifest, self.scratch_root)

        self.alternate_source = self.output_root / "alternate-source"
        self.alternate_source.mkdir(mode=0o700)
        self._copy_sources(REPO_ROOT, self.alternate_source)
        changed_member = self.alternate_source / OPERATIONS_MEMBERS[0]
        changed_member.write_bytes(changed_member.read_bytes() + b"alternate fixture\n")
        self.alternate_manifest_root = self.output_root / "alternate-manifests"
        self.alternate_manifest_root.mkdir(mode=0o700)
        self.alternate_manifest = create_operations_manifest(
            self.alternate_source, self.run_id, self.alternate_manifest_root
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
    def _copy_sources(source: Path, destination: Path) -> None:
        for relative in OPERATIONS_MEMBERS:
            target = destination / relative
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(source / relative, target)
            target.chmod(0o644)

    def _install(self, source: Path, manifest: Path, scratch: Path):
        return install_operations_fixture(
            source,
            manifest,
            self.run_id,
            scratch,
            expected_tool_sha256=self.install_tool_sha256,
        )

    @staticmethod
    def _snapshot(root: Path) -> tuple[tuple[object, ...], ...]:
        snapshot: list[tuple[object, ...]] = []
        if not root.exists():
            return ()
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

    def _arm_record_failure(self):
        sentinel = create_fault_sentinel(
            self.fault_scratch_root,
            self.fault_run_root,
            self.run_id,
            environ=self.fault_environment,
        )
        self.assertTrue(sentinel.is_file())
        self.assertTrue(
            fault_injection_authorized(
                self.fault_scratch_root,
                self.fault_run_root,
                self.run_id,
                environ=self.fault_environment,
            )
        )
        return mock.patch(
            "local_operations_installation._write_record",
            side_effect=OSError("injected local record-write failure"),
        )

    def test_record_write_failure_preserves_existing_install_and_removes_stage(self) -> None:
        current_target = os.readlink(self.first.current)
        record_path = self.first.path / self.run_id / "operations-release.json"
        prior_record = record_path.read_bytes()
        before = self._snapshot(self.scratch_root)

        with self._arm_record_failure() as write_record:
            with self.assertRaisesRegex(
                OperationsInstallError, "installation-publish-failed"
            ):
                self._install(
                    self.alternate_source, self.alternate_manifest, self.scratch_root
                )
        self.assertEqual(write_record.call_count, 1)

        self.assertEqual(self._snapshot(self.scratch_root), before)
        self.assertEqual(os.readlink(self.first.current), current_target)
        self.assertEqual(self.first.current.resolve(strict=True), self.first.path)
        self.assertEqual(record_path.read_bytes(), prior_record)
        self.assertEqual(
            list((self.scratch_root / self.run_id / "versions").iterdir()),
            [self.first.path],
        )
        self.assertFalse(
            any(path.name.startswith(".install-") for path in self.scratch_root.rglob("*"))
        )

    def test_first_record_write_failure_publishes_no_installation(self) -> None:
        fresh_scratch = self.output_root / "fresh-installations"
        fresh_scratch.mkdir(mode=0o700)

        with self._arm_record_failure() as write_record:
            with self.assertRaisesRegex(
                OperationsInstallError, "installation-publish-failed"
            ):
                self._install(self.source_root, self.manifest, fresh_scratch)
        self.assertEqual(write_record.call_count, 1)

        run_root = fresh_scratch / self.run_id
        self.assertFalse((run_root / "current").exists())
        versions = run_root / "versions"
        self.assertEqual(list(versions.iterdir()), [])
        self.assertFalse(
            any(path.name.startswith(".install-") for path in fresh_scratch.rglob("*"))
        )

    def test_alternate_manifest_is_valid_and_distinct_before_injection(self) -> None:
        initial_digest = verify_operations_manifest(
            self.source_root, self.run_id, self.manifest
        )
        alternate_digest = verify_operations_manifest(
            self.alternate_source, self.run_id, self.alternate_manifest
        )

        self.assertNotEqual(initial_digest, alternate_digest)


if __name__ == "__main__":
    unittest.main(verbosity=2)

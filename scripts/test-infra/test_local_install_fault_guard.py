#!/usr/bin/env python3
"""Verify local install fault injection is confined to a RUN_ID temp root."""

from __future__ import annotations

import os
from pathlib import Path
import shutil
import stat
import sys
import tempfile
import unittest


sys.dont_write_bytecode = True
SCRIPT_DIR = Path(__file__).resolve().parent
sys.path.insert(0, str(SCRIPT_DIR))

from local_install_fault_guard import (
    FAULT_ENV,
    SENTINEL_NAME,
    FaultGuardError,
    create_fault_sentinel,
    fault_injection_authorized,
)


class LocalInstallFaultGuardTests(unittest.TestCase):
    def setUp(self) -> None:
        self.run_id = "prd-88-fault-fixture"
        self.output_temp = tempfile.TemporaryDirectory(prefix="orion2-prd-88-")
        self.output_root = Path(self.output_temp.name).resolve()
        self.scratch_root = self.output_root / "scratch"
        self.scratch_root.mkdir(mode=0o700)
        self.environ = {FAULT_ENV: "1"}

    def tearDown(self) -> None:
        self.output_temp.cleanup()
        self.assertFalse(self.output_root.exists())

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

    def test_checker_sentinel_and_explicit_test_variable_allow_only_run_root(self) -> None:
        run_root = self.scratch_root / self.run_id
        sentinel = create_fault_sentinel(
            self.scratch_root, run_root, self.run_id, environ=self.environ
        )

        self.assertEqual(sentinel.name, SENTINEL_NAME)
        self.assertTrue(sentinel.is_file())
        self.assertFalse(sentinel.is_symlink())
        self.assertEqual(stat.S_IMODE(sentinel.stat().st_mode), 0o600)
        self.assertEqual(
            sentinel.read_text(encoding="ascii"),
            f"{SENTINEL_NAME}\nrun_id={self.run_id}\n",
        )
        self.assertTrue(
            fault_injection_authorized(
                self.scratch_root, run_root, self.run_id, environ=self.environ
            )
        )

    def test_staging_production_and_default_roots_are_rejected_without_writes(self) -> None:
        candidate_roots = (
            self.output_root / "staging" / self.run_id,
            self.output_root / "production" / self.run_id,
            Path("/opt/orion2"),
            Path("/etc/orion2"),
        )
        before = self._snapshot(self.output_root)
        for run_root in candidate_roots:
            with self.subTest(run_root=run_root):
                with self.assertRaisesRegex(FaultGuardError, "fault-target-not-run-root"):
                    create_fault_sentinel(
                        self.scratch_root,
                        run_root,
                        self.run_id,
                        environ=self.environ,
                    )
                with self.assertRaisesRegex(FaultGuardError, "fault-target-not-run-root"):
                    fault_injection_authorized(
                        self.scratch_root,
                        run_root,
                        self.run_id,
                        environ=self.environ,
                    )
                self.assertEqual(self._snapshot(self.output_root), before)


if __name__ == "__main__":
    unittest.main(verbosity=2)

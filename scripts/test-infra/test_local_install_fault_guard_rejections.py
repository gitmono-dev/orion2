#!/usr/bin/env python3
"""Verify local installation fault guard rejects ambient and invalid sentinels."""

from __future__ import annotations

import os
from pathlib import Path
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


class LocalInstallFaultGuardRejectionTests(unittest.TestCase):
    def setUp(self) -> None:
        self.output_temp = tempfile.TemporaryDirectory(prefix="orion2-prd-94-")
        self.output_root = Path(self.output_temp.name).resolve()
        self.scratch_root = self.output_root / "scratch"
        self.scratch_root.mkdir(mode=0o700)
        self.run_id = "prd-94-negative-a"
        self.other_run_id = "prd-94-negative-b"
        self.environ = {FAULT_ENV: "1"}

    def tearDown(self) -> None:
        self.output_temp.cleanup()
        self.assertFalse(self.output_root.exists())

    def _run_root(self, run_id: str | None = None) -> Path:
        root = self.scratch_root / (run_id or self.run_id)
        root.mkdir(mode=0o700, exist_ok=True)
        return root

    def _sentinel(self, run_id: str | None = None) -> Path:
        selected = run_id or self.run_id
        root = self.scratch_root / selected
        return create_fault_sentinel(
            self.scratch_root, root, selected, environ=self.environ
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

    def _assert_rejected_without_changes(
        self, run_id: str, *, environ: dict[str, str], reason: str
    ) -> None:
        root = self.scratch_root / run_id
        before = self._snapshot(self.scratch_root)
        with self.assertRaisesRegex(FaultGuardError, reason):
            fault_injection_authorized(
                self.scratch_root, root, run_id, environ=environ
            )
        self.assertEqual(self._snapshot(self.scratch_root), before)

    def test_checker_creation_without_explicit_test_variable_has_no_side_effect(self) -> None:
        root = self.scratch_root / self.run_id
        before = self._snapshot(self.scratch_root)
        with self.assertRaisesRegex(FaultGuardError, "fault-injection-disabled"):
            create_fault_sentinel(
                self.scratch_root, root, self.run_id, environ={}
            )
        self.assertEqual(self._snapshot(self.scratch_root), before)
        self.assertFalse(root.exists())

    def test_ambient_variable_without_sentinel_does_not_authorize(self) -> None:
        self._run_root()
        self._assert_rejected_without_changes(
            self.run_id, environ=self.environ, reason="invalid-fault-sentinel"
        )

    def test_valid_sentinel_without_test_variable_does_not_authorize(self) -> None:
        self._sentinel()
        self._assert_rejected_without_changes(
            self.run_id, environ={}, reason="fault-injection-disabled"
        )

    def test_missing_sentinel_is_rejected_without_changes(self) -> None:
        self._run_root()
        self._assert_rejected_without_changes(
            self.run_id, environ=self.environ, reason="invalid-fault-sentinel"
        )

    def test_mismatched_sentinel_content_is_rejected_without_changes(self) -> None:
        sentinel = self._sentinel()
        sentinel.write_text("wrong marker\n", encoding="ascii")
        self._assert_rejected_without_changes(
            self.run_id, environ=self.environ, reason="invalid-fault-sentinel"
        )

    def test_non_regular_sentinel_is_rejected_without_changes(self) -> None:
        root = self._run_root()
        (root / SENTINEL_NAME).mkdir(mode=0o700)
        self._assert_rejected_without_changes(
            self.run_id, environ=self.environ, reason="invalid-fault-sentinel"
        )

    def test_symlink_sentinel_is_rejected_without_changes(self) -> None:
        root = self._run_root()
        decoy = root / "decoy"
        decoy.write_text("fixture only", encoding="ascii")
        (root / SENTINEL_NAME).symlink_to(decoy)
        self._assert_rejected_without_changes(
            self.run_id, environ=self.environ, reason="invalid-fault-sentinel"
        )

    def test_sentinel_from_another_run_id_is_rejected_without_changes(self) -> None:
        foreign = self._sentinel()
        foreign_content = foreign.read_bytes()
        other_root = self._run_root(self.other_run_id)
        other_sentinel = other_root / SENTINEL_NAME
        other_sentinel.write_bytes(foreign_content)
        other_sentinel.chmod(0o600)
        self._assert_rejected_without_changes(
            self.other_run_id,
            environ=self.environ,
            reason="invalid-fault-sentinel",
        )


if __name__ == "__main__":
    unittest.main(verbosity=2)

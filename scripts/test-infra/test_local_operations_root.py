#!/usr/bin/env python3
"""Offline fixtures for canonical local operations helper loading."""

from __future__ import annotations

import contextlib
import hashlib
import tempfile
import unittest
from pathlib import Path

import local_operations_record
from local_operations_record import ModuleRootError, load_selection_helper


_HELPER_SOURCE = "VALUE = 'trusted-root'\n"


class LocalOperationsRootTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temp = tempfile.TemporaryDirectory()
        self.root = Path(self.temp.name) / "trusted"
        self.hostile = Path(self.temp.name) / "hostile"
        self.root.mkdir()
        self.hostile.mkdir()
        self.script = self.root / "local_operations_record.py"
        self.script.write_text("# synthetic fixture entrypoint\n", encoding="utf-8")
        self.helper = self.root / "local_operations_run_selection.py"
        self.helper.write_text(_HELPER_SOURCE, encoding="utf-8")

    def tearDown(self) -> None:
        self.temp.cleanup()

    def test_hostile_cwd_cannot_replace_same_root_helper(self) -> None:
        decoy = self.hostile / self.helper.name
        decoy.write_text("VALUE = 'hostile-cwd'\n", encoding="utf-8")
        with contextlib.chdir(self.hostile):
            module, loaded_path, digest = load_selection_helper(self.script)

        self.assertEqual(module.VALUE, "trusted-root")
        self.assertEqual(loaded_path, self.helper.resolve())
        self.assertEqual(digest, hashlib.sha256(_HELPER_SOURCE.encode()).hexdigest())

    def test_missing_helper_fails_before_module_load(self) -> None:
        self.helper.unlink()
        with self.assertRaises(ModuleRootError) as error:
            load_selection_helper(self.script)
        self.assertEqual(error.exception.reason, "selector")

    def test_non_regular_helper_is_rejected(self) -> None:
        self.helper.unlink()
        self.helper.mkdir()
        with self.assertRaises(ModuleRootError) as error:
            load_selection_helper(self.script)
        self.assertEqual(error.exception.reason, "selector")

    def test_symlink_helper_is_rejected(self) -> None:
        self.helper.unlink()
        target = self.root / "selector-target.py"
        target.write_text(_HELPER_SOURCE, encoding="utf-8")
        self.helper.symlink_to(target)
        with self.assertRaises(ModuleRootError) as error:
            load_selection_helper(self.script)
        self.assertEqual(error.exception.reason, "selector")

    def test_symlink_entrypoint_is_rejected(self) -> None:
        alias = self.root / "entrypoint-alias.py"
        alias.symlink_to(self.script)
        with self.assertRaises(ModuleRootError) as error:
            load_selection_helper(alias)
        self.assertEqual(error.exception.reason, "entrypoint")

    def test_symlink_parent_entrypoint_is_rejected(self) -> None:
        alias_root = Path(self.temp.name) / "alias"
        alias_root.symlink_to(self.root, target_is_directory=True)
        with self.assertRaises(ModuleRootError) as error:
            load_selection_helper(alias_root / self.script.name)
        self.assertEqual(error.exception.reason, "entrypoint")

    def test_real_record_fixture_uses_its_canonical_sibling_and_readback_hash(self) -> None:
        expected = Path(local_operations_record.__file__).resolve().with_name(
            "local_operations_run_selection.py"
        )
        self.assertEqual(Path(local_operations_record.SELECTION_HELPER_PATH), expected)
        self.assertEqual(
            local_operations_record.SELECTION_HELPER_SHA256,
            hashlib.sha256(expected.read_bytes()).hexdigest(),
        )


if __name__ == "__main__":
    unittest.main(verbosity=2)

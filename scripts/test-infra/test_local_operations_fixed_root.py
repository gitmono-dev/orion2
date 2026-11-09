#!/usr/bin/env python3
"""Offline fixtures for fixed local operations roots and source identities."""

from __future__ import annotations

import contextlib
import stat
import tempfile
import unittest
from pathlib import Path

from local_operations_fixed_root import (
    FixedRootError,
    run_from_verified_root,
    source_bundle_sha256,
    verify_fixed_root,
    write_local_source_record,
)


class LocalOperationsFixedRootTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temp = tempfile.TemporaryDirectory()
        self.base = Path(self.temp.name).resolve()
        self.root = self.base / "trusted"
        self.root.mkdir()
        (self.root / "local_operations_aggregate.py").write_text(
            "VALUE = 'trusted-root'\n", encoding="utf-8"
        )
        (self.root / "test_local_operations_aggregate.py").write_text(
            "VALUE = 'trusted-test'\n", encoding="utf-8"
        )
        self.record = self.base / "source.sha256"
        self.digest = source_bundle_sha256(self.root)
        write_local_source_record(self.record, self.digest)

    def tearDown(self) -> None:
        self.temp.cleanup()

    def test_canonical_root_hashes_stably_and_reads_back_private_record(self) -> None:
        first = verify_fixed_root(self.root, self.record)
        second = verify_fixed_root(self.root, self.record)

        self.assertEqual(first.root, self.root)
        self.assertEqual(first.source_sha256, self.digest)
        self.assertEqual(second, first)
        self.assertEqual(stat.S_IMODE(self.record.stat().st_mode), 0o600)

    def test_relative_root_is_rejected_before_runner_or_record_read(self) -> None:
        calls: list[Path] = []
        with self.assertRaises(FixedRootError) as error:
            run_from_verified_root(
                Path("relative-root"),
                self.base / "missing-record",
                lambda verified: calls.append(verified.root),
            )

        self.assertEqual(error.exception.args[0], "root")
        self.assertEqual(calls, [])

    def test_symlink_root_is_rejected_before_runner(self) -> None:
        alias = self.base / "root-alias"
        alias.symlink_to(self.root, target_is_directory=True)
        calls: list[Path] = []

        with self.assertRaises(FixedRootError) as error:
            run_from_verified_root(
                alias, self.record, lambda verified: calls.append(verified.root)
            )

        self.assertEqual(error.exception.args[0], "root")
        self.assertEqual(calls, [])

    def test_symlink_parent_root_is_rejected_before_runner(self) -> None:
        alias_parent = self.base / "parent-alias"
        alias_parent.symlink_to(self.base, target_is_directory=True)
        calls: list[Path] = []

        with self.assertRaises(FixedRootError) as error:
            run_from_verified_root(
                alias_parent / self.root.name,
                self.record,
                lambda verified: calls.append(verified.root),
            )

        self.assertEqual(error.exception.args[0], "root")
        self.assertEqual(calls, [])

    def test_noncanonical_root_is_rejected_before_runner(self) -> None:
        child = self.root / "child"
        child.mkdir()
        noncanonical = child / ".."
        calls: list[Path] = []

        with self.assertRaises(FixedRootError) as error:
            run_from_verified_root(
                noncanonical,
                self.record,
                lambda verified: calls.append(verified.root),
            )

        self.assertEqual(error.exception.args[0], "root")
        self.assertEqual(calls, [])

    def test_hostile_cwd_cannot_change_root_or_source_readback(self) -> None:
        hostile = self.base / "hostile"
        hostile.mkdir()
        decoy = hostile / "local_operations_aggregate.py"
        decoy.write_text("VALUE = 'hostile-cwd'\n", encoding="utf-8")
        calls: list[Path] = []

        with contextlib.chdir(hostile):
            result = run_from_verified_root(
                self.root,
                self.record,
                lambda verified: calls.append(verified.root) or verified,
            )

        self.assertEqual(calls, [self.root])
        self.assertEqual(result.source_sha256, self.digest)
        self.assertEqual(decoy.read_text(encoding="utf-8"), "VALUE = 'hostile-cwd'\n")

    def test_changed_source_is_rejected_before_runner(self) -> None:
        source = self.root / "local_operations_aggregate.py"
        source.write_text("VALUE = 'changed-root'\n", encoding="utf-8")
        calls: list[Path] = []

        with self.assertRaises(FixedRootError) as error:
            run_from_verified_root(
                self.root, self.record, lambda verified: calls.append(verified.root)
            )

        self.assertEqual(error.exception.args[0], "source-mismatch")
        self.assertEqual(calls, [])

    def test_symlink_source_file_is_rejected(self) -> None:
        source = self.root / "test_local_operations_aggregate.py"
        source.unlink()
        target = self.base / "outside.py"
        target.write_text("VALUE = 'outside'\n", encoding="utf-8")
        source.symlink_to(target)

        with self.assertRaises(FixedRootError) as error:
            verify_fixed_root(self.root, self.record)

        self.assertEqual(error.exception.args[0], "source-file")

    def test_non_regular_source_file_is_rejected(self) -> None:
        source = self.root / "test_local_operations_aggregate.py"
        source.unlink()
        source.mkdir()

        with self.assertRaises(FixedRootError) as error:
            verify_fixed_root(self.root, self.record)

        self.assertEqual(error.exception.args[0], "source-file")

    def test_symlink_source_record_is_rejected(self) -> None:
        self.record.unlink()
        target = self.base / "record-target"
        target.write_text(f"sha256:{self.digest}\n", encoding="ascii")
        target.chmod(0o600)
        self.record.symlink_to(target)

        with self.assertRaises(FixedRootError):
            verify_fixed_root(self.root, self.record)

    def test_malformed_source_record_is_rejected(self) -> None:
        self.record.write_text("not-a-source-sha\n", encoding="ascii")

        with self.assertRaises(FixedRootError) as error:
            verify_fixed_root(self.root, self.record)

        self.assertEqual(error.exception.args[0], "record-value")

    def test_existing_record_cannot_be_overwritten(self) -> None:
        with self.assertRaises(FixedRootError) as error:
            write_local_source_record(self.record, self.digest)

        self.assertEqual(error.exception.args[0], "record-create")
        self.assertEqual(verify_fixed_root(self.root, self.record).source_sha256, self.digest)

    def test_source_identity_records_require_sha256(self) -> None:
        with self.assertRaises(FixedRootError) as error:
            write_local_source_record(self.base / "invalid.sha256", "invalid")

        self.assertEqual(error.exception.args[0], "record-value")
        self.assertFalse((self.base / "invalid.sha256").exists())


if __name__ == "__main__":
    unittest.main(verbosity=2)

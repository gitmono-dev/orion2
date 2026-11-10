#!/usr/bin/env python3
"""Offline fixtures for local cutover tool provenance."""

from __future__ import annotations

import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest import mock


sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
import local_operator_provenance as provenance


class LocalOperatorProvenanceTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temporary = tempfile.TemporaryDirectory(prefix="orion2-prd97-")
        self.root = Path(self.temporary.name)
        for relative in provenance.MEMBERS:
            target = self.root / relative
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes((Path(__file__).resolve().parents[2] / relative).read_bytes())
        self.sha = "d" * 40
        self.environment = mock.patch.dict(os.environ, {"ORION_EXPECTED_OPERATOR_TOOL_SHA": self.sha})
        self.environment.start()
        self.commands = mock.patch.object(provenance.subprocess, "run")
        self.command = self.commands.start()
        self.command.side_effect = lambda command, **kwargs: subprocess.CompletedProcess(
            command, 0, stdout=self.sha + "\n" if command[1] == "rev-parse" else "e" * 40 + "\n", stderr=""
        )

    def tearDown(self) -> None:
        self.commands.stop()
        self.environment.stop()
        self.temporary.cleanup()

    def create(self) -> Path:
        return provenance.create_record(self.root, self.root / "operator-provenance.json")

    def test_expected_sha_and_head_are_checked_before_members(self) -> None:
        with mock.patch.dict(os.environ, {"ORION_EXPECTED_OPERATOR_TOOL_SHA": ""}):
            with self.assertRaisesRegex(ValueError, "required"):
                self.create()
        self.command.side_effect = lambda command, **kwargs: subprocess.CompletedProcess(
            command, 0, stdout="f" * 40 + "\n", stderr=""
        )
        with self.assertRaisesRegex(ValueError, "head-mismatch"):
            self.create()

    def test_record_readback_binds_exact_frozen_member_set(self) -> None:
        path = self.create()
        with mock.patch.dict(os.environ, {"ORION_OPERATOR_PROVENANCE_RECORD": str(path)}):
            self.assertIn(self.sha, provenance.verify_operator(self.root))
        body = json.loads(path.read_text())["provenance"]
        self.assertEqual([member["path"] for member in body["members"]], list(provenance.MEMBERS))

    def test_member_change_and_record_tampering_are_rejected(self) -> None:
        path = self.create()
        with mock.patch.dict(os.environ, {"ORION_OPERATOR_PROVENANCE_RECORD": str(path)}):
            (self.root / provenance.MEMBERS[0]).write_text("changed\n")
            with self.assertRaisesRegex(ValueError, "member-mismatch"):
                provenance.verify_operator(self.root)
        envelope = json.loads(path.read_text())
        envelope["provenance"]["operator_tool_sha"] = "f" * 40
        path.write_text(json.dumps(envelope))
        with mock.patch.dict(os.environ, {"ORION_OPERATOR_PROVENANCE_RECORD": str(path)}):
            with self.assertRaisesRegex(ValueError, "pin-mismatch|digest-mismatch"):
                provenance.verify_operator(self.root)

    def test_public_symlink_and_missing_records_are_rejected(self) -> None:
        path = self.create()
        path.chmod(0o644)
        with mock.patch.dict(os.environ, {"ORION_OPERATOR_PROVENANCE_RECORD": str(path)}):
            with self.assertRaisesRegex(ValueError, "invalid-operator-record"):
                provenance.verify_operator(self.root)
        path.unlink()
        with mock.patch.dict(os.environ, {"ORION_OPERATOR_PROVENANCE_RECORD": str(path)}):
            with self.assertRaises(OSError):
                provenance.verify_operator(self.root)


if __name__ == "__main__":
    unittest.main(verbosity=2)

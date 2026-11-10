#!/usr/bin/env python3
"""Offline checks for the shared local cutover contract."""

from __future__ import annotations

import json
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest import mock


sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
import local_cutover_contract as contract


class LocalCutoverContractTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temporary = tempfile.TemporaryDirectory(prefix="orion2-prd68-")
        self.root = Path(self.temporary.name)
        self.root.chmod(0o700)
        self.identity = contract.default_identity()

    def tearDown(self) -> None:
        self.temporary.cleanup()

    def reject(self, reason: str, function, *args) -> None:
        with self.assertRaisesRegex(contract.CutoverContractError, reason):
            function(*args)

    def test_three_modes_share_exact_identity_and_cleanup(self) -> None:
        records = [contract.contract_record(mode, "prd-68", self.identity) for mode in contract.MODES]
        self.assertEqual(len({json.dumps(record["contract"]["request"]["candidate"], sort_keys=True) for record in records}), 1)
        for record in records:
            self.assertEqual(record["contract"]["checks"]["business_data_writes"], 0)
            self.assertEqual(record["contract"]["checks"]["cleanup"], "complete")
            self.assertEqual(record["contract"]["request"]["trust_domain"], "local-test")

    def test_unauthorized_identity_and_incompatible_schema_are_rejected(self) -> None:
        changed = dict(self.identity, deployment_sha="c" * 40)
        self.reject("unauthorized", contract.fixture_input, "rehearse", "prd-68", changed)
        changed = dict(self.identity, binary_schema=0)
        self.reject("unauthorized", contract.fixture_input, "cutover", "prd-68", changed)
        self.reject("candidate-deployment", contract.candidate_identity, "a" * 40, "b" * 64, "c" * 40)

    def test_staging_and_production_trust_cannot_be_selected(self) -> None:
        request = contract.fixture_input("observe", "prd-68", self.identity)
        self.assertNotIn("staging", json.dumps(request))
        self.assertNotIn("production", json.dumps(request))
        self.assertEqual(request["trust_domain"], "local-test")

    def test_modes_and_run_ids_are_closed_sets(self) -> None:
        self.reject("invalid-cutover-mode", contract.fixture_input, "production", "prd-68", self.identity)
        self.reject("invalid-run-id", contract.fixture_input, "rehearse", "../escape", self.identity)

    def test_record_is_private_canonical_and_read_back(self) -> None:
        path = contract.write_record("rehearse", "prd-68", self.identity, self.root)
        self.assertEqual(path.stat().st_mode & 0o777, 0o600)
        self.assertEqual(path.read_bytes(), contract.canonical_json(json.loads(path.read_text())))
        self.reject("invalid-fixture-root", contract.write_record, "observe", "prd-68", self.identity, Path("relative"))

    def test_offline_checks_create_and_remove_their_default_temporary_root(self) -> None:
        for mode in contract.MODES:
            contract.offline_check(mode, f"prd-68-{mode}")
        self.assertEqual(list(self.root.iterdir()), [])

    def test_readback_mismatch_is_rejected(self) -> None:
        original = Path.read_bytes
        with mock.patch.object(Path, "read_bytes", autospec=True, return_value=b"{}\n"):
            self.reject("readback", contract.write_record, "rehearse", "prd-68", self.identity, self.root)
        self.assertTrue(original)


if __name__ == "__main__":
    unittest.main(verbosity=2)

#!/usr/bin/env python3
"""Offline input snapshot tests for the local staging core smoke."""

from __future__ import annotations

import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
import unittest

import importlib.util

SCRIPT_DIR = Path(__file__).resolve().parent
sys.path.insert(0, str(SCRIPT_DIR))
# run-integration.sh exports its shell options; they are not Python variables.
os.environ.pop("SHELLOPTS", None)
fixture_spec = importlib.util.spec_from_file_location(
    "local_build_bundle_fixtures", SCRIPT_DIR / "test-local-build-bundle.py"
)
assert fixture_spec is not None and fixture_spec.loader is not None
bundle_fixtures = importlib.util.module_from_spec(fixture_spec)
sys.modules[fixture_spec.name] = bundle_fixtures
fixture_spec.loader.exec_module(bundle_fixtures)
core_spec = importlib.util.spec_from_file_location(
    "local_staging_core", SCRIPT_DIR / "local-staging-core.py"
)
assert core_spec is not None and core_spec.loader is not None
local_staging_core = importlib.util.module_from_spec(core_spec)
core_spec.loader.exec_module(local_staging_core)

CoreError = local_staging_core.CoreError
SCHEMA = local_staging_core.SCHEMA
SNAPSHOT_KEYS = local_staging_core.SNAPSHOT_KEYS
create_snapshot = local_staging_core.create_snapshot
read_snapshot = local_staging_core.read_snapshot
verified_bundle = local_staging_core.verified_bundle


class LocalStagingCoreTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temporary = tempfile.TemporaryDirectory(prefix="orion2-prd-15-")
        self.root = Path(self.temporary.name).resolve()
        self.candidate = "a" * 40
        self.binary = b"#!/bin/sh\nexit 0\n"
        digest = hashlib.sha256(self.binary).hexdigest()
        self.bundle = self.root / f"orion-server-sha256-{digest}.tar"
        bundle_fixtures.write_fixture_archive(
            self.bundle,
            bundle_fixtures.manifest_for(self.binary, self.candidate, self.candidate),
            self.binary,
        )
        self.worker = self.root / "staging-worker"
        self.worker.write_text("#!/bin/sh\nprintf 'staging-worker 0.1.0\\n'\n", encoding="utf-8")
        self.worker.chmod(0o700)
        self.snapshot = self.root / "core-input.json"
        create_snapshot(self.bundle, self.worker, self.candidate, self.snapshot)

    def tearDown(self) -> None:
        self.temporary.cleanup()

    def test_snapshot_has_exact_identity_fields_and_canonical_encoding(self) -> None:
        document = read_snapshot(self.snapshot)
        self.assertEqual(set(document), SNAPSHOT_KEYS)
        self.assertEqual(document["schema"], SCHEMA)
        self.assertEqual(document["candidate_sha"], document["deployment_sha"])
        self.assertEqual(document["worker_version"], "0.1.0")
        self.assertEqual(document["binary_sha256"], hashlib.sha256(self.binary).hexdigest())
        self.assertEqual(document["bundle_sha256"], hashlib.sha256(self.bundle.read_bytes()).hexdigest())

    def test_bundle_verifier_accepts_the_sealed_bundle(self) -> None:
        self.assertEqual(verified_bundle(self.bundle, self.candidate), read_snapshot(self.snapshot)["build_id"])

    def test_snapshot_duplicate_keys_and_extra_fields_are_rejected(self) -> None:
        original = self.snapshot.read_text()
        self.snapshot.write_text(original.replace("{", '{"schema":"duplicate",', 1))
        with self.assertRaises(CoreError):
            read_snapshot(self.snapshot)
        document = json.loads(original)
        document["extra"] = "unexpected"
        self.snapshot.write_text(json.dumps(document, sort_keys=True, separators=(",", ":")) + "\n")
        with self.assertRaisesRegex(CoreError, "snapshot-fields"):
            read_snapshot(self.snapshot)

    def test_snapshot_requires_private_regular_nosymlink_file(self) -> None:
        self.snapshot.chmod(0o644)
        with self.assertRaisesRegex(CoreError, "snapshot-permissions"):
            read_snapshot(self.snapshot)
        self.snapshot.unlink()
        self.snapshot.symlink_to(self.root / "other.json")
        with self.assertRaisesRegex(CoreError, "snapshot-file"):
            read_snapshot(self.snapshot)

    def test_snapshot_deployment_must_match_candidate(self) -> None:
        document = json.loads(self.snapshot.read_text())
        document["deployment_sha"] = "b" * 40
        self.snapshot.write_text(json.dumps(document, sort_keys=True, separators=(",", ":")) + "\n")
        with self.assertRaisesRegex(CoreError, "snapshot-deployment"):
            read_snapshot(self.snapshot)

    def test_snapshot_cannot_be_replaced(self) -> None:
        with self.assertRaises(FileExistsError):
            create_snapshot(self.bundle, self.worker, self.candidate, self.snapshot)

    def test_wrong_source_and_changed_bundle_are_rejected(self) -> None:
        with self.assertRaises(CoreError):
            verified_bundle(self.bundle, "b" * 40)
        self.bundle.chmod(0o600)
        self.bundle.write_bytes(self.bundle.read_bytes() + b"garbage")
        self.bundle.chmod(0o400)
        with self.assertRaises(CoreError):
            verified_bundle(self.bundle, self.candidate)

    def test_worker_version_and_hash_changes_are_detected(self) -> None:
        self.worker.write_text("#!/bin/sh\nprintf 'unexpected\\n'\n", encoding="utf-8")
        self.worker.chmod(0o700)
        with self.assertRaises(CoreError):
            create_snapshot(self.bundle, self.worker, self.candidate, self.root / "other-core-input.json")

    def test_worker_symlink_is_rejected(self) -> None:
        alias = self.root / "worker-link"
        alias.symlink_to(self.worker)
        other = self.root / "symlink-case"
        other.mkdir()
        with self.assertRaises(OSError):
            create_snapshot(self.bundle, alias, self.candidate, other / "core-input.json")

    def test_version_flag_uses_crate_version(self) -> None:
        root = Path(__file__).resolve().parents[2]
        result = subprocess.run(
            [str(root / "target/debug/staging-worker"), "--version"],
            cwd=root, check=False, capture_output=True, text=True, timeout=120,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertRegex(result.stdout, r"^staging-worker [0-9]+\.[0-9]+\.[0-9]+\n$")

    def test_run_rechecks_worker_identity_before_starting_smoke(self) -> None:
        environment = os.environ.copy()
        environment["RUN_ID"] = "prd-15-reject"
        self.worker.write_text("#!/bin/sh\n# changed\nprintf 'staging-worker 0.1.0\\n'\n", encoding="utf-8")
        self.worker.chmod(0o700)
        result = subprocess.run(
            [
                sys.executable,
                str(SCRIPT_DIR / "local-staging-core.py"),
                "run",
                "--bundle", str(self.bundle),
                "--worker", str(self.worker),
                "--snapshot", str(self.snapshot),
            ],
            env=environment, check=False, capture_output=True, text=True,
        )
        self.assertEqual(result.returncode, 2)
        self.assertIn("snapshot-worker", result.stderr)
        self.assertFalse((self.root / "core-result.json").exists())


if __name__ == "__main__":
    unittest.main(verbosity=2)

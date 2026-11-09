#!/usr/bin/env python3
"""Offline fixtures for the local image-run record producer."""

from __future__ import annotations

import hashlib
import importlib.util
import json
import stat
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch


SCRIPT = Path(__file__).with_name("build-local-image-record.py")
SPEC = importlib.util.spec_from_file_location("build_local_image_record", SCRIPT)
assert SPEC is not None and SPEC.loader is not None
PRODUCER = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(PRODUCER)

CANDIDATE = "1" * 40
RELEASE_HEAD = "2" * 40


class LocalImageBuildRecordTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temp = tempfile.TemporaryDirectory()
        self.root = Path(self.temp.name)
        self.record_dir = self.root / "records"
        self.record_dir.mkdir(mode=0o700)
        self.binary = self.root / "orion-server"
        self.binary.write_bytes(b"built-orion-server-test-binary")
        self.record = self.record_dir / "image-run.json"

    def tearDown(self) -> None:
        self.temp.cleanup()

    def invoke(self, candidate: str = CANDIDATE) -> int:
        args = ["--candidate", candidate, "--release-head", RELEASE_HEAD, "--record", str(self.record)]
        return PRODUCER.main(args)

    def test_success_builds_offline_and_writes_resolvable_sealed_record(self) -> None:
        with (
            patch.object(PRODUCER, "ROOT", self.root),
            patch.object(PRODUCER, "OUTPUT_BINARY", self.binary),
            patch.object(PRODUCER.subprocess, "run", return_value=subprocess.CompletedProcess([], 0)) as run,
        ):
            self.assertEqual(self.invoke(), 0)

        run.assert_called_once_with(
            ["cargo", "build", "--offline", "--locked", "--release", "-p", "orion-server"],
            cwd=self.root,
            check=False,
        )
        self.assertEqual(stat.S_IMODE(self.record.stat().st_mode), 0o400)
        actual = json.loads(self.record.read_text(encoding="utf-8"))
        self.assertEqual(
            actual,
            {
                "schema": "orion2.image-run.v1",
                "build_id": "sha256-" + hashlib.sha256(self.binary.read_bytes()).hexdigest(),
                "status": "completed",
                "conclusion": "success",
                "candidate_sha": CANDIDATE,
                "release_head_sha": RELEASE_HEAD,
            },
        )

        resolver = SCRIPT.with_name("resolve-image-record.py")
        result = subprocess.run(
            [
                "python3",
                str(resolver),
                "--completed-success",
                "--candidate",
                CANDIDATE,
                "--release-head",
                RELEASE_HEAD,
                "--record",
                str(self.record),
            ],
            check=False,
            capture_output=True,
            text=True,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, actual["build_id"] + "\n")
        self.assertEqual(list(self.record_dir.glob(".image-run-*")), [])

    def test_failed_build_does_not_write_record(self) -> None:
        with (
            patch.object(PRODUCER, "ROOT", self.root),
            patch.object(PRODUCER, "OUTPUT_BINARY", self.binary),
            patch.object(PRODUCER.subprocess, "run", return_value=subprocess.CompletedProcess([], 23)),
        ):
            self.assertEqual(self.invoke(), 2)
        self.assertFalse(self.record.exists())
        self.assertEqual(list(self.record_dir.glob(".image-run-*")), [])

    def test_missing_binary_does_not_write_record(self) -> None:
        with (
            patch.object(PRODUCER, "ROOT", self.root),
            patch.object(PRODUCER, "OUTPUT_BINARY", self.root / "missing"),
            patch.object(PRODUCER.subprocess, "run", return_value=subprocess.CompletedProcess([], 0)),
        ):
            self.assertEqual(self.invoke(), 2)
        self.assertFalse(self.record.exists())
        self.assertEqual(list(self.record_dir.glob(".image-run-*")), [])

    def test_invalid_sha_is_rejected_before_build(self) -> None:
        with patch.object(PRODUCER.subprocess, "run") as run:
            self.assertEqual(self.invoke("not-a-sha"), 2)
        run.assert_not_called()
        self.assertFalse(self.record.exists())

    def test_existing_record_is_not_overwritten(self) -> None:
        original = b"existing record\n"
        self.record.write_bytes(original)
        with (
            patch.object(PRODUCER, "ROOT", self.root),
            patch.object(PRODUCER, "OUTPUT_BINARY", self.binary),
            patch.object(PRODUCER.subprocess, "run") as run,
        ):
            self.assertEqual(self.invoke(), 2)
        run.assert_not_called()
        self.assertEqual(self.record.read_bytes(), original)
        self.assertEqual(list(self.record_dir.glob(".image-run-*")), [])

    def test_untrusted_output_directory_is_rejected_before_build(self) -> None:
        self.record_dir.chmod(0o770)
        with (
            patch.object(PRODUCER, "ROOT", self.root),
            patch.object(PRODUCER, "OUTPUT_BINARY", self.binary),
            patch.object(PRODUCER.subprocess, "run") as run,
        ):
            self.assertEqual(self.invoke(), 2)
        run.assert_not_called()
        self.assertFalse(self.record.exists())
        self.assertEqual(list(self.record_dir.glob(".image-run-*")), [])

    def test_symlink_output_directory_is_rejected_before_build(self) -> None:
        alias = self.root / "alias"
        alias.symlink_to(self.record_dir, target_is_directory=True)
        destination = alias / "image-run.json"
        with (
            patch.object(PRODUCER, "ROOT", self.root),
            patch.object(PRODUCER, "OUTPUT_BINARY", self.binary),
            patch.object(PRODUCER.subprocess, "run") as run,
        ):
            args = ["--candidate", CANDIDATE, "--release-head", RELEASE_HEAD, "--record", str(destination)]
            self.assertEqual(PRODUCER.main(args), 2)
        run.assert_not_called()
        self.assertFalse((self.record_dir / "image-run.json").exists())
        self.assertEqual(list(self.record_dir.glob(".image-run-*")), [])


if __name__ == "__main__":
    unittest.main(verbosity=2)

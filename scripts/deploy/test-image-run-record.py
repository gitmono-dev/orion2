#!/usr/bin/env python3
"""Offline tests for the local image build record resolver."""

from __future__ import annotations

import json
import importlib.util
import os
import stat
import subprocess
import sys
import tempfile
from types import SimpleNamespace
from unittest.mock import patch
import unittest
from pathlib import Path


def resolve_sibling(root: Path, name: str) -> Path | None:
    root_path = Path(os.path.abspath(root))
    try:
        if root_path.resolve(strict=True) != root_path:
            return None
        candidate = root_path / name
        info = candidate.lstat()
        if not stat.S_ISREG(info.st_mode) or stat.S_ISLNK(info.st_mode):
            return None
        resolved = candidate.resolve(strict=True)
    except OSError:
        return None
    if resolved != candidate or resolved.parent != root_path:
        return None
    return resolved


TEST_SCRIPT = Path(os.path.abspath(__file__))
try:
    test_script_info = TEST_SCRIPT.lstat()
except OSError as error:
    raise RuntimeError("test script path is unavailable") from error
if (
    not stat.S_ISREG(test_script_info.st_mode)
    or stat.S_ISLNK(test_script_info.st_mode)
    or TEST_SCRIPT.resolve(strict=True) != TEST_SCRIPT
):
    raise RuntimeError("test script path is not canonical")
SCRIPT_ROOT = TEST_SCRIPT.parent
RESOLVER = resolve_sibling(SCRIPT_ROOT, "resolve-image-record.py")
if RESOLVER is None:
    raise RuntimeError("image record resolver is missing from the test script root")
CANDIDATE = "a" * 40
RELEASE_HEAD = "b" * 40
SPEC = importlib.util.spec_from_file_location("resolve_image_record", RESOLVER)
if SPEC is None or SPEC.loader is None:
    raise RuntimeError("could not load image record resolver")
RESOLVER_MODULE = importlib.util.module_from_spec(SPEC)
sys.dont_write_bytecode = True
SPEC.loader.exec_module(RESOLVER_MODULE)


def record(**updates: object) -> dict[str, object]:
    value: dict[str, object] = {
        "schema": "orion2.image-run.v1",
        "build_id": "local-build-20261109-01",
        "status": "completed",
        "conclusion": "success",
        "candidate_sha": CANDIDATE,
        "release_head_sha": RELEASE_HEAD,
    }
    value.update(updates)
    return value


class ImageRunRecordTests(unittest.TestCase):
    def setUp(self) -> None:
        self.directory = tempfile.TemporaryDirectory(prefix="orion2-image-record-")
        self.root = Path(self.directory.name)
        self.path = self.root / "record.json"
        self.write_record(record())

    def tearDown(self) -> None:
        self.directory.cleanup()

    def write_record(self, value: dict[str, object] | bytes) -> None:
        content = value if isinstance(value, bytes) else json.dumps(value).encode()
        if self.path.exists():
            self.path.chmod(0o600)
        self.path.write_bytes(content)
        self.path.chmod(0o400)

    def invoke(
        self,
        *args: str,
        candidate: str = CANDIDATE,
        release_head: str = RELEASE_HEAD,
        script: Path = RESOLVER,
        cwd: Path | None = None,
    ) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [
                sys.executable,
                str(script),
                "--completed-success",
                "--candidate",
                candidate,
                "--release-head",
                release_head,
                "--record",
                str(self.path),
                *args,
            ],
            check=False,
            capture_output=True,
            text=True,
            cwd=cwd,
        )

    def test_completed_success_returns_build_id_only(self) -> None:
        result = self.invoke()
        self.assertEqual(result.returncode, 0)
        self.assertEqual(result.stdout, "local-build-20261109-01\n")
        self.assertEqual(result.stderr, "")

    def test_resolver_is_resolved_from_the_test_script_root(self) -> None:
        self.assertEqual(RESOLVER.parent, SCRIPT_ROOT)
        self.assertEqual(resolve_sibling(SCRIPT_ROOT, RESOLVER.name), RESOLVER)

    def test_resolver_accepts_trusted_filesystem_root(self) -> None:
        with patch.object(RESOLVER_MODULE.sys, "argv", [str(RESOLVER)]):
            RESOLVER_MODULE.verify_entrypoint()

    def test_resolver_root_rejects_symlink_ancestor(self) -> None:
        target = self.root / "trusted-root"
        target.mkdir()
        link = self.root / "root-link"
        link.symlink_to(target, target_is_directory=True)
        with self.assertRaises(RESOLVER_MODULE.Rejected) as error:
            RESOLVER_MODULE.verify_directory_chain(link)
        self.assertEqual(error.exception.reason, "root")

    def test_resolver_root_rejects_untrusted_directory_owner(self) -> None:
        directory = self.root / "untrusted-owner"
        directory.mkdir()
        original_lstat = Path.lstat

        def lstat_with_untrusted_owner(path: Path) -> os.stat_result | SimpleNamespace:
            info = original_lstat(path)
            if path == directory:
                return SimpleNamespace(st_mode=info.st_mode, st_uid=info.st_uid + 10000)
            return info

        with patch.object(Path, "lstat", lstat_with_untrusted_owner):
            with self.assertRaises(RESOLVER_MODULE.Rejected) as error:
                RESOLVER_MODULE.verify_directory_chain(directory)
        self.assertEqual(error.exception.reason, "root")

    def test_resolver_root_rejects_group_writable_directory(self) -> None:
        directory = self.root / "group-writable"
        directory.mkdir()
        script = directory / RESOLVER.name
        script.write_bytes(RESOLVER.read_bytes())
        directory.chmod(0o770)
        try:
            with self.assertRaises(RESOLVER_MODULE.Rejected) as error:
                RESOLVER_MODULE.verify_entrypoint_paths(script, script)
            self.assertEqual(error.exception.reason, "root")
        finally:
            directory.chmod(0o700)

    def test_resolver_root_rejects_other_writable_directory(self) -> None:
        directory = self.root / "other-writable"
        directory.mkdir()
        script = directory / RESOLVER.name
        script.write_bytes(RESOLVER.read_bytes())
        directory.chmod(0o777)
        try:
            with self.assertRaises(RESOLVER_MODULE.Rejected) as error:
                RESOLVER_MODULE.verify_entrypoint_paths(script, script)
            self.assertEqual(error.exception.reason, "root")
        finally:
            directory.chmod(0o700)

    def test_resolver_root_rejects_group_writable_file(self) -> None:
        script = self.root / "group-writable-resolver.py"
        script.write_bytes(RESOLVER.read_bytes())
        script.chmod(0o664)
        with self.assertRaises(RESOLVER_MODULE.Rejected) as error:
            RESOLVER_MODULE.verify_entrypoint_paths(script, script)
        self.assertEqual(error.exception.reason, "root")

    def test_resolver_root_rejects_other_writable_file(self) -> None:
        script = self.root / "other-writable-resolver.py"
        script.write_bytes(RESOLVER.read_bytes())
        script.chmod(0o642)
        with self.assertRaises(RESOLVER_MODULE.Rejected) as error:
            RESOLVER_MODULE.verify_entrypoint_paths(script, script)
        self.assertEqual(error.exception.reason, "root")

    def test_unsafe_root_is_rejected_before_record_read(self) -> None:
        directory = self.root / "unsafe-runner"
        directory.mkdir()
        script = directory / RESOLVER.name
        script.write_bytes(RESOLVER.read_bytes())
        script.chmod(0o644)
        directory.chmod(0o777)
        try:
            result = subprocess.run(
                [
                    sys.executable,
                    str(script),
                    "--completed-success",
                    "--candidate",
                    CANDIDATE,
                    "--release-head",
                    RELEASE_HEAD,
                    "--record",
                    str(self.path),
                ],
                check=False,
                capture_output=True,
                text=True,
            )
        finally:
            directory.chmod(0o700)
        self.assertEqual(result.returncode, 2)
        self.assertEqual(result.stdout, "")
        self.assertEqual(result.stderr, "image record resolution rejected: root\n")

    def test_fixture_runner_rejects_symlink_entrypoint(self) -> None:
        symlink = self.root / "test-image-run-record.py"
        symlink.symlink_to(TEST_SCRIPT)
        result = subprocess.run(
            [sys.executable, str(symlink)],
            check=False,
            capture_output=True,
            text=True,
            cwd=self.root,
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(result.stdout, "")
        self.assertIn("test script path is not canonical", result.stderr)

    def test_sibling_lookup_rejects_missing_resolver(self) -> None:
        self.assertIsNone(resolve_sibling(self.root, "missing-resolver.py"))

    def test_sibling_lookup_rejects_non_regular_resolver(self) -> None:
        resolver = self.root / "resolve-image-record.py"
        resolver.mkdir()
        self.assertIsNone(resolve_sibling(self.root, resolver.name))

    def test_sibling_lookup_rejects_symlink_resolver(self) -> None:
        resolver = self.root / "resolve-image-record.py"
        resolver.symlink_to(RESOLVER)
        self.assertIsNone(resolve_sibling(self.root, resolver.name))

    def test_invocation_ignores_hostile_current_directory(self) -> None:
        hostile = self.root / "hostile"
        decoy = hostile / "scripts" / "deploy" / RESOLVER.name
        decoy.parent.mkdir(parents=True)
        decoy.write_text("raise SystemExit(91)\n", encoding="utf-8")
        decoy.chmod(0o400)
        result = self.invoke(cwd=hostile)
        self.assertEqual(result.returncode, 0)
        self.assertEqual(result.stdout, "local-build-20261109-01\n")
        self.assertEqual(result.stderr, "")

    def test_invocation_rejects_symlink_entrypoint(self) -> None:
        symlink = self.root / "resolver-link.py"
        symlink.symlink_to(RESOLVER)
        result = self.invoke(script=symlink)
        self.assertEqual(result.returncode, 2)
        self.assertEqual(result.stdout, "")
        self.assertEqual(result.stderr, "image record resolution rejected: resolver\n")

    def test_resolver_rejects_mismatched_entrypoint_path(self) -> None:
        alternate = self.root / "alternate-resolver.py"
        with patch.object(RESOLVER_MODULE.sys, "argv", [str(alternate)]):
            with self.assertRaises(RESOLVER_MODULE.Rejected) as error:
                RESOLVER_MODULE.verify_entrypoint()
        self.assertEqual(error.exception.reason, "resolver")

    def test_rejects_running_status(self) -> None:
        self.write_record(record(status="in_progress"))
        self.assert_rejected("status")

    def test_rejects_unknown_status(self) -> None:
        self.write_record(record(status="paused"))
        self.assert_rejected("status")

    def test_rejects_failed_conclusion(self) -> None:
        self.write_record(record(conclusion="failure"))
        self.assert_rejected("conclusion")

    def test_rejects_candidate_mismatch(self) -> None:
        self.write_record(record(candidate_sha="c" * 40))
        self.assert_rejected("candidate")

    def test_rejects_malformed_candidate_argument(self) -> None:
        self.assert_rejected("usage", candidate="not-a-sha")

    def test_rejects_release_head_mismatch(self) -> None:
        self.write_record(record(release_head_sha="c" * 40))
        self.assert_rejected("release-head")

    def test_rejects_malformed_release_head_argument(self) -> None:
        self.assert_rejected("usage", release_head="not-a-sha")

    def test_rejects_malformed_record_candidate_sha(self) -> None:
        self.write_record(record(candidate_sha="not-a-sha"))
        self.assert_rejected("record")

    def test_rejects_malformed_record_release_head_sha(self) -> None:
        self.write_record(record(release_head_sha="not-a-sha"))
        self.assert_rejected("record")

    def test_rejects_invalid_build_id(self) -> None:
        self.write_record(record(build_id="../outside"))
        self.assert_rejected("build-id")

    def test_rejects_unknown_field(self) -> None:
        value = record()
        value["workflow_url"] = "https://example.invalid"
        self.write_record(value)
        self.assert_rejected("record")

    def test_rejects_missing_field(self) -> None:
        value = record()
        del value["conclusion"]
        self.write_record(value)
        self.assert_rejected("record")

    def test_rejects_duplicate_json_key(self) -> None:
        content = (
            '{"schema":"orion2.image-run.v1","schema":"orion2.image-run.v1",'
            '"build_id":"local-build-01","status":"completed",'
            '"conclusion":"success","candidate_sha":"'
            + CANDIDATE
            + '","release_head_sha":"'
            + RELEASE_HEAD
            + '"}'
        ).encode()
        self.write_record(content)
        self.assert_rejected("record")

    def test_rejects_malformed_json(self) -> None:
        self.write_record(b"{")
        self.assert_rejected("record")

    def test_rejects_symlink(self) -> None:
        target = self.root / "target.json"
        target.write_bytes(self.path.read_bytes())
        target.chmod(0o400)
        self.path.unlink()
        self.path.symlink_to(target)
        self.assert_rejected("record")

    def test_rejects_writable_record(self) -> None:
        self.path.chmod(0o600)
        self.assert_rejected("record-permissions")

    def test_rejects_non_regular_record(self) -> None:
        self.path.unlink()
        self.path.mkdir()
        self.assert_rejected("record")

    def test_rejects_oversized_record(self) -> None:
        self.write_record(b" " * 65_537)
        self.assert_rejected("record-size")

    def test_rejects_record_changed_during_read(self) -> None:
        current = self.path.stat()
        before = SimpleNamespace(
            st_dev=current.st_dev,
            st_ino=current.st_ino,
            st_mode=current.st_mode,
            st_uid=current.st_uid,
            st_size=current.st_size,
            st_mtime_ns=current.st_mtime_ns,
            st_ctime_ns=current.st_ctime_ns,
        )
        after = SimpleNamespace(
            st_dev=before.st_dev,
            st_ino=before.st_ino,
            st_mode=before.st_mode,
            st_uid=before.st_uid,
            st_size=before.st_size,
            st_mtime_ns=before.st_mtime_ns,
            st_ctime_ns=before.st_ctime_ns + 1,
        )
        with patch("os.fstat", side_effect=[before, after]):
            with self.assertRaises(RESOLVER_MODULE.Rejected) as error:
                RESOLVER_MODULE.read_record(str(self.path))
        self.assertEqual(error.exception.reason, "record-changed")

    def test_rejects_repeated_mode(self) -> None:
        self.assert_rejected("usage", "--completed-success")

    def test_rejects_repeated_record_argument(self) -> None:
        self.assert_rejected("usage", "--record", str(self.path))

    def test_rejects_missing_required_argument(self) -> None:
        self.assert_rejected("usage", "--record")

    def assert_rejected(
        self,
        reason: str,
        *args: str,
        candidate: str = CANDIDATE,
        release_head: str = RELEASE_HEAD,
    ) -> None:
        result = self.invoke(*args, candidate=candidate, release_head=release_head)
        self.assertEqual(result.returncode, 2)
        self.assertEqual(result.stdout, "")
        self.assertEqual(
            result.stderr,
            f"image record resolution rejected: {reason}\n",
        )


if __name__ == "__main__":
    unittest.main()

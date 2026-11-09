#!/usr/bin/env python3
"""Offline fixtures for deterministic local orion-server build bundles."""

from __future__ import annotations

import hashlib
import importlib.util
import io
import json
import os
import stat
import subprocess
import tarfile
import tempfile
import unittest
from argparse import Namespace
from pathlib import Path
from unittest.mock import patch


SCRIPT_DIR = Path(__file__).resolve().parent
PACKAGER_PATH = SCRIPT_DIR / "package-local-build-bundle.py"
VERIFIER_PATH = SCRIPT_DIR / "verify-local-build-bundle.py"


def load_module(name: str, path: Path):
    spec = importlib.util.spec_from_file_location(name, path)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


PACKAGER = load_module("package_local_build_bundle", PACKAGER_PATH)
VERIFIER = load_module("verify_local_build_bundle", VERIFIER_PATH)

CANDIDATE = "1" * 40
SOURCE_SHA = "2" * 40
BINARY = b"local-orion-server-build-fixture\n"


def manifest_for(binary: bytes, candidate: str = CANDIDATE, source_sha: str = SOURCE_SHA) -> dict[str, object]:
    digest = hashlib.sha256(binary).hexdigest()
    return {
        "schema": "orion2.build-bundle.v1",
        "build_id": f"sha256-{digest}",
        "binary_sha256": digest,
        "binary_size": len(binary),
        "candidate_sha": candidate,
        "source_sha": source_sha,
    }


def write_fixture_archive(
    path: Path,
    manifest: dict[str, object],
    binary: bytes,
    *,
    extra: bool = False,
    duplicate: bool = False,
    reverse: bool = False,
    symlink: bool = False,
) -> None:
    manifest_bytes = (json.dumps(manifest, separators=(",", ":"), sort_keys=True) + "\n").encode()
    members = [
        ("manifest.json", manifest_bytes, 0o400, tarfile.REGTYPE),
        ("orion-server", binary, 0o500, tarfile.REGTYPE),
    ]
    if duplicate:
        members.insert(1, members[0])
    if reverse:
        members.reverse()
    if symlink:
        members[1] = ("orion-server", b"", 0o777, tarfile.SYMTYPE)
    if extra:
        members.append(("unexpected", b"", 0o400, tarfile.REGTYPE))

    with path.open("wb") as output:
        with tarfile.open(fileobj=output, mode="w", format=tarfile.USTAR_FORMAT) as archive:
            for name, content, mode, member_type in members:
                member = tarfile.TarInfo(name)
                member.size = len(content)
                member.mode = mode
                member.uid = 0
                member.gid = 0
                member.uname = ""
                member.gname = ""
                member.mtime = 0
                member.type = member_type
                if member_type == tarfile.SYMTYPE:
                    member.linkname = "../outside"
                archive.addfile(member, io.BytesIO(content))
    path.chmod(0o400)


class LocalBuildBundleTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temp = tempfile.TemporaryDirectory(prefix="orion-build-bundle-")
        self.root = Path(self.temp.name)
        self.output = self.root / "bundles"
        self.output.mkdir(mode=0o700)
        self.binary = self.root / "orion-server"
        self.binary.write_bytes(BINARY)
        self.record = self.root / "image-run.json"
        self.write_record()

    def tearDown(self) -> None:
        self.temp.cleanup()

    def write_record(self, build_binary: bytes = BINARY) -> None:
        record = {
            "schema": "orion2.image-run.v1",
            "build_id": "sha256-" + hashlib.sha256(build_binary).hexdigest(),
            "status": "completed",
            "conclusion": "success",
            "candidate_sha": CANDIDATE,
            "release_head_sha": SOURCE_SHA,
        }
        self.record.write_text(json.dumps(record, separators=(",", ":"), sort_keys=True) + "\n", encoding="utf-8")
        self.record.chmod(0o400)

    @property
    def build_id(self) -> str:
        return "sha256-" + hashlib.sha256(BINARY).hexdigest()

    @property
    def bundle(self) -> Path:
        return self.output / f"orion-server-{self.build_id}.tar"

    def package_args(self, output: Path | None = None, binary: Path | None = None) -> list[str]:
        return [
            "--candidate",
            CANDIDATE,
            "--release-head",
            SOURCE_SHA,
            "--binary",
            str(binary or self.binary),
            "--record",
            str(self.record),
            "--output-dir",
            str(output or self.output),
        ]

    def run_package(self, *args: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            ["python3", str(PACKAGER_PATH), *args],
            check=False,
            capture_output=True,
            text=True,
        )

    def run_verify(self, bundle: Path | None = None, candidate: str = CANDIDATE) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [
                "python3",
                str(VERIFIER_PATH),
                "--bundle",
                str(bundle or self.bundle),
                "--candidate",
                candidate,
                "--source-sha",
                SOURCE_SHA,
            ],
            check=False,
            capture_output=True,
            text=True,
        )

    def test_package_and_independent_verifier_round_trip(self) -> None:
        result = self.run_package(*self.package_args())
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, self.build_id + "\n")
        self.assertEqual(result.stderr, "")
        self.assertEqual(stat.S_IMODE(self.bundle.stat().st_mode), 0o400)

        verified = self.run_verify()
        self.assertEqual(verified.returncode, 0, verified.stderr)
        self.assertEqual(verified.stdout, self.build_id + "\n")
        self.assertEqual(verified.stderr, "")
        with tarfile.open(self.bundle, "r:") as archive:
            self.assertEqual(archive.getnames(), ["manifest.json", "orion-server"])
            self.assertEqual(archive.getmember("manifest.json").mode, 0o400)
            self.assertEqual(archive.getmember("orion-server").mode, 0o500)

    def test_two_independent_packages_are_byte_deterministic(self) -> None:
        second_output = self.root / "second"
        second_output.mkdir(mode=0o700)
        first = self.run_package(*self.package_args())
        second = self.run_package(*self.package_args(output=second_output))
        self.assertEqual(first.returncode, 0, first.stderr)
        self.assertEqual(second.returncode, 0, second.stderr)
        second_bundle = second_output / self.bundle.name
        self.assertEqual(self.bundle.read_bytes(), second_bundle.read_bytes())

    def test_record_and_binary_digest_must_match(self) -> None:
        self.binary.write_bytes(b"changed after local build record\n")
        result = self.run_package(*self.package_args())
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(result.stdout, "")
        self.assertFalse(self.bundle.exists())
        self.assertEqual(list(self.output.glob(".build-bundle-*")), [])

    def test_invalid_sha_is_rejected_without_bundle(self) -> None:
        args = self.package_args()
        args[1] = "ABC"
        result = self.run_package(*args)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(result.stdout, "")
        self.assertFalse(self.bundle.exists())

    def test_existing_bundle_is_never_overwritten(self) -> None:
        original = b"existing bundle\n"
        self.bundle.write_bytes(original)
        result = self.run_package(*self.package_args())
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(self.bundle.read_bytes(), original)
        self.assertEqual(list(self.output.glob(".build-bundle-*")), [])

    def test_symlink_binary_is_rejected(self) -> None:
        alias = self.root / "binary-alias"
        alias.symlink_to(self.binary)
        result = self.run_package(*self.package_args(binary=alias))
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse(self.bundle.exists())

    def test_untrusted_output_directory_is_rejected(self) -> None:
        self.output.chmod(0o770)
        result = self.run_package(*self.package_args())
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse(self.bundle.exists())
        self.assertEqual(list(self.output.iterdir()), [])

    def test_verifier_rejects_wrong_candidate_without_stdout(self) -> None:
        created = self.run_package(*self.package_args())
        self.assertEqual(created.returncode, 0, created.stderr)
        rejected = self.run_verify(candidate="3" * 40)
        self.assertEqual(rejected.returncode, 2)
        self.assertEqual(rejected.stdout, "")

    def test_verifier_rejects_symlink_archive(self) -> None:
        other = self.root / self.bundle.name
        other.write_bytes(b"not an archive")
        other.chmod(0o400)
        self.bundle.symlink_to(other)
        result = self.run_verify()
        self.assertEqual(result.returncode, 2)
        self.assertEqual(result.stdout, "")

    def test_verifier_rejects_corrupt_header(self) -> None:
        write_fixture_archive(self.bundle, manifest_for(BINARY), BINARY)
        self.bundle.chmod(0o600)
        content = bytearray(self.bundle.read_bytes())
        content[0] ^= 0x01
        self.bundle.write_bytes(content)
        self.bundle.chmod(0o400)
        result = self.run_verify()
        self.assertEqual(result.returncode, 2)
        self.assertEqual(result.stdout, "")

    def test_verifier_rejects_extra_member(self) -> None:
        write_fixture_archive(self.bundle, manifest_for(BINARY), BINARY, extra=True)
        result = self.run_verify()
        self.assertEqual(result.returncode, 2)

    def test_verifier_rejects_duplicate_member(self) -> None:
        write_fixture_archive(self.bundle, manifest_for(BINARY), BINARY, duplicate=True)
        result = self.run_verify()
        self.assertEqual(result.returncode, 2)

    def test_verifier_rejects_wrong_member_order(self) -> None:
        write_fixture_archive(self.bundle, manifest_for(BINARY), BINARY, reverse=True)
        result = self.run_verify()
        self.assertEqual(result.returncode, 2)

    def test_verifier_rejects_symlink_member(self) -> None:
        write_fixture_archive(self.bundle, manifest_for(BINARY), BINARY, symlink=True)
        result = self.run_verify()
        self.assertEqual(result.returncode, 2)

    def test_verifier_rejects_wrong_archive_mode(self) -> None:
        write_fixture_archive(self.bundle, manifest_for(BINARY), BINARY)
        self.bundle.chmod(0o600)
        result = self.run_verify()
        self.assertEqual(result.returncode, 2)

    def test_verifier_rejects_binary_digest_mismatch(self) -> None:
        write_fixture_archive(self.bundle, manifest_for(BINARY), b"altered binary\n")
        result = self.run_verify()
        self.assertEqual(result.returncode, 2)

    def test_verifier_detects_archive_change_during_read(self) -> None:
        write_fixture_archive(self.bundle, manifest_for(BINARY), BINARY)
        original_hash_member = VERIFIER.hash_member

        def mutate_after_hash(archive: tarfile.TarFile, member: tarfile.TarInfo) -> tuple[str, int]:
            result = original_hash_member(archive, member)
            self.bundle.chmod(0o600)
            with self.bundle.open("ab") as output:
                output.write(b"changed")
            self.bundle.chmod(0o400)
            return result

        with patch.object(VERIFIER, "hash_member", side_effect=mutate_after_hash):
            with self.assertRaises(VERIFIER.BundleError):
                VERIFIER.verify_bundle(self.bundle, CANDIDATE, SOURCE_SHA)

    def test_publish_failure_cleans_staging_and_target(self) -> None:
        args = Namespace(
            binary=str(self.binary),
            record=str(self.record),
            output_dir=str(self.output),
            candidate=CANDIDATE,
            release_head=SOURCE_SHA,
        )
        with patch.object(PACKAGER.os, "link", side_effect=OSError("fixture publish failure")):
            with self.assertRaises(PACKAGER.PackageError):
                PACKAGER.create_bundle(args)
        self.assertFalse(self.bundle.exists())
        self.assertEqual(list(self.output.glob(".build-bundle-*")), [])


if __name__ == "__main__":
    unittest.main(verbosity=2)

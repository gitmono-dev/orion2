#!/usr/bin/env python3
"""Offline fixtures for the local build bundle runtime smoke driver."""

from __future__ import annotations

import hashlib
import importlib.util
import contextlib
import io
import json
import os
import stat
import sys
import tarfile
import tempfile
from pathlib import Path
from unittest import mock


SCRIPT = Path(__file__).with_name("run-local-build-bundle-smoke.py")
SPEC = importlib.util.spec_from_file_location("local_bundle_smoke", SCRIPT)
assert SPEC is not None and SPEC.loader is not None
SMOKE = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = SMOKE
SPEC.loader.exec_module(SMOKE)

CANDIDATE = "a" * 40
SOURCE_SHA = "b" * 40
BINARY = b"#!/bin/sh\nexit 0\n"
DIGEST = hashlib.sha256(BINARY).hexdigest()
BUILD_ID = f"sha256-{DIGEST}"


def tar_info(name: str, content: bytes, mode: int = 0o400) -> tarfile.TarInfo:
    info = tarfile.TarInfo(name)
    info.size = len(content)
    info.mode = mode
    info.uid = 0
    info.gid = 0
    info.uname = ""
    info.gname = ""
    info.mtime = 0
    info.type = tarfile.REGTYPE
    return info


def make_bundle(
    directory: Path,
    *,
    content: bytes = BINARY,
    manifest_digest: str = DIGEST,
    manifest_size_delta: int = 0,
    extras: list[tarfile.TarInfo] | None = None,
) -> Path:
    bundle = directory / f"orion-server-{BUILD_ID}.tar"
    manifest = {
        "schema": "orion2.build-bundle.v1",
        "build_id": BUILD_ID,
        "binary_sha256": manifest_digest,
        "binary_size": len(content) + manifest_size_delta,
        "candidate_sha": CANDIDATE,
        "source_sha": SOURCE_SHA,
    }
    manifest_bytes = (json.dumps(manifest, separators=(",", ":"), sort_keys=True) + "\n").encode()
    with bundle.open("wb") as output:
        with tarfile.open(fileobj=output, mode="w", format=tarfile.USTAR_FORMAT) as archive:
            archive.addfile(tar_info("manifest.json", manifest_bytes), io.BytesIO(manifest_bytes))
            archive.addfile(tar_info("orion-server", content, 0o500), io.BytesIO(content))
            for extra in extras or []:
                archive.addfile(extra, io.BytesIO(b"extra") if extra.isfile() else None)
    bundle.chmod(0o400)
    return bundle


class LocalBuildBundleSmokeFixtures:
    def __init__(self) -> None:
        self.passed = 0

    def check(self, condition: bool, name: str) -> None:
        if not condition:
            raise AssertionError(name)
        self.passed += 1

    def rejected(self, callback, reason: str, name: str) -> None:
        try:
            callback()
        except SMOKE.SmokeError as error:
            self.check(error.reason == reason, name)
            return
        raise AssertionError(f"{name}: accepted invalid input")

    def arguments_are_bounded(self) -> None:
        for values, name in [
            (["--bundle", "relative.tar", "--candidate", CANDIDATE, "--source-sha", SOURCE_SHA, "--run-id", "run"], "absolute bundle path required"),
            (["--bundle", "/tmp/bundle.tar", "--candidate", "x", "--source-sha", SOURCE_SHA, "--run-id", "run"], "malformed candidate rejected"),
            (["--bundle", "/tmp/bundle.tar", "--candidate", CANDIDATE, "--source-sha", SOURCE_SHA, "--run-id", "bad/id"], "malformed RUN_ID rejected"),
        ]:
            with contextlib.redirect_stderr(io.StringIO()):
                try:
                    SMOKE.parse_args(values)
                except SystemExit as error:
                    self.check(error.code == 2, name)
                else:
                    raise AssertionError(f"{name}: invalid input accepted")

    def valid_bundle_extracts_with_exact_identity(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            bundle = make_bundle(root)
            destination = root / "orion-server"
            build_id = SMOKE.extract_verified_binary(bundle, CANDIDATE, SOURCE_SHA, destination)
            self.check(build_id == BUILD_ID, "verified build ID returned")
            self.check(destination.read_bytes() == BINARY, "only expected binary copied")
            info = destination.lstat()
            self.check(stat.S_ISREG(info.st_mode) and not stat.S_ISLNK(info.st_mode), "extracted file is regular")
            self.check(stat.S_IMODE(info.st_mode) == 0o500, "extracted file mode is 0500")

    def verifier_identity_mismatch_rejects_before_extract(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            bundle = make_bundle(root)
            destination = root / "orion-server"
            self.rejected(
                lambda: SMOKE.extract_verified_binary(bundle, "c" * 40, SOURCE_SHA, destination),
                "bundle-verification",
                "candidate mismatch rejected",
            )
            self.check(not destination.exists(), "identity mismatch creates no output")

    def malformed_archives_are_rejected(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            extra = tar_info("unexpected", b"extra")
            extra.size = len(b"extra")
            bundle = make_bundle(root, extras=[extra])
            self.rejected(lambda: SMOKE.extract_verified_binary(bundle, CANDIDATE, SOURCE_SHA, root / "out"), "bundle-verification", "extra member rejected")

        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            duplicate = tar_info("orion-server", b"extra", 0o500)
            bundle = make_bundle(root, extras=[duplicate])
            self.rejected(lambda: SMOKE.extract_verified_binary(bundle, CANDIDATE, SOURCE_SHA, root / "out"), "bundle-verification", "duplicate member rejected")

        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            symlink = tarfile.TarInfo("orion-server")
            symlink.type = tarfile.SYMTYPE
            symlink.linkname = "../../outside"
            bundle = make_bundle(root, extras=[symlink])
            self.rejected(lambda: SMOKE.extract_verified_binary(bundle, CANDIDATE, SOURCE_SHA, root / "out"), "bundle-verification", "archive symlink rejected")

    def digest_size_and_file_type_are_verified(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            bundle = make_bundle(root, manifest_digest="0" * 64)
            self.rejected(lambda: SMOKE.extract_verified_binary(bundle, CANDIDATE, SOURCE_SHA, root / "out"), "bundle-verification", "binary digest mismatch rejected")

        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            bundle = make_bundle(root, manifest_size_delta=1)
            self.rejected(lambda: SMOKE.extract_verified_binary(bundle, CANDIDATE, SOURCE_SHA, root / "out"), "bundle-verification", "binary size mismatch rejected")

        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            bundle = make_bundle(root)
            bundle.chmod(0o600)
            self.rejected(lambda: SMOKE.extract_verified_binary(bundle, CANDIDATE, SOURCE_SHA, root / "out"), "bundle-verification", "writable bundle rejected")

        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            bundle = make_bundle(root)
            link = root / "link.tar"
            link.symlink_to(bundle)
            self.rejected(lambda: SMOKE.extract_verified_binary(link, CANDIDATE, SOURCE_SHA, root / "out"), "bundle-verification", "bundle symlink rejected")

    def verifier_to_extractor_change_is_rejected(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            bundle = make_bundle(root)
            original_verify = SMOKE.verify_with_prd12

            def verify_then_mutate(path: Path, candidate: str, source_sha: str) -> str:
                build_id = original_verify(path, candidate, source_sha)
                with tarfile.open(path, "r:") as archive:
                    archive.next()
                    binary_member = archive.next()
                    assert binary_member is not None
                    offset = binary_member.offset_data
                path.chmod(0o600)
                descriptor = os.open(path, os.O_RDWR)
                try:
                    original_byte = os.pread(descriptor, 1, offset)
                    changed_byte = bytes([original_byte[0] ^ 1])
                    os.pwrite(descriptor, changed_byte, offset)
                    os.fsync(descriptor)
                finally:
                    os.close(descriptor)
                    path.chmod(0o400)
                return build_id

            with mock.patch.object(SMOKE, "verify_with_prd12", side_effect=verify_then_mutate):
                self.rejected(
                    lambda: SMOKE.extract_verified_binary(bundle, CANDIDATE, SOURCE_SHA, root / "out"),
                    "binary-digest",
                    "bundle change after verifier is rejected",
                )
            self.check(not (root / "out").exists(), "changed bundle creates no executable")

    def archive_change_during_copy_is_rejected_and_removed(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            bundle = make_bundle(root)
            destination = root / "out"
            original_copy = SMOKE.copy_binary_member

            def copy_then_append(source, target, expected_digest: str, expected_size: int) -> None:
                original_copy(source, target, expected_digest, expected_size)
                bundle.chmod(0o600)
                with bundle.open("ab") as archive:
                    archive.write(b"x")
                bundle.chmod(0o400)

            with mock.patch.object(SMOKE, "copy_binary_member", side_effect=copy_then_append):
                self.rejected(
                    lambda: SMOKE.extract_verified_binary(bundle, CANDIDATE, SOURCE_SHA, destination),
                    "bundle-changed",
                    "archive change during extraction is rejected",
                )
            self.check(not destination.exists(), "changed archive leaves no executable")

    def runtime_uses_only_fixed_local_runner_and_cleans_extract(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            bundle = make_bundle(Path(temporary))
            calls: list[tuple[list[str], dict[str, str]]] = []

            def fake_execute(command: list[str], _cwd: Path, env: dict[str, str]) -> int:
                calls.append((command, dict(env)))
                if command == [str(SMOKE.INTEGRATION_RUNNER)]:
                    binary = Path(env["ORION_SERVER_BIN"])
                    info = binary.lstat()
                    self.check(stat.S_ISREG(info.st_mode), "runner sees regular extracted binary")
                    self.check(stat.S_IMODE(info.st_mode) == 0o500, "runner sees read/execute-only binary")
                    self.check(env["RUN_ID"] == "prd-13-test-fixture", "runner receives chosen RUN_ID")
                return 0

            with mock.patch.object(SMOKE, "execute", side_effect=fake_execute):
                result = SMOKE.run_smoke(bundle, CANDIDATE, SOURCE_SHA, "prd-13-test-fixture")
            self.check(result == 0, "runtime driver succeeds")
            self.check(calls[0][0] == [str(SMOKE.CLEANUP_CHECK)], "existing RUN_ID checked before start")
            self.check(calls[1][0] == [str(SMOKE.INTEGRATION_RUNNER)], "fixed integration runner invoked directly")
            self.check(calls[2][0] == [str(SMOKE.CLEANUP_CHECK)], "existing cleanup checker run after integration")
            self.check(";" not in " ".join(calls[1][0]), "runner argv contains no shell program")
            self.check(not Path(calls[1][1]["ORION_SERVER_BIN"]).exists(), "private extracted binary removed after run")

    def occupied_run_id_blocks_before_start(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            bundle = make_bundle(Path(temporary))
            calls: list[list[str]] = []

            def occupied(command: list[str], _cwd: Path, _env: dict[str, str]) -> int:
                calls.append(command)
                return 1

            with mock.patch.object(SMOKE, "execute", side_effect=occupied):
                self.rejected(
                    lambda: SMOKE.run_smoke(bundle, CANDIDATE, SOURCE_SHA, "prd-13-test-fixture"),
                    "run-id-in-use",
                    "existing RUN_ID rejected",
                )
            self.check(calls == [[str(SMOKE.CLEANUP_CHECK)]], "integration not started for occupied RUN_ID")

    def runner_failure_is_preserved_and_cleaned(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            bundle = make_bundle(Path(temporary))
            calls: list[list[str]] = []

            def fail_runner(command: list[str], _cwd: Path, _env: dict[str, str]) -> int:
                calls.append(command)
                return 23 if command == [str(SMOKE.INTEGRATION_RUNNER)] else 0

            with mock.patch.object(SMOKE, "execute", side_effect=fail_runner):
                result = SMOKE.run_smoke(bundle, CANDIDATE, SOURCE_SHA, "prd-13-test-failure")
            self.check(result == 23, "integration failure status preserved")
            self.check(calls[-1] == [str(SMOKE.CLEANUP_CHECK)], "cleanup checker runs after integration failure")

    def cleanup_failure_overrides_success(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            bundle = make_bundle(Path(temporary))
            calls: list[list[str]] = []
            extracted: list[str] = []

            def fail_cleanup(command: list[str], _cwd: Path, env: dict[str, str]) -> int:
                calls.append(command)
                if command == [str(SMOKE.INTEGRATION_RUNNER)]:
                    extracted.append(env["ORION_SERVER_BIN"])
                return 9 if len(calls) == 3 else 0

            with mock.patch.object(SMOKE, "execute", side_effect=fail_cleanup):
                with contextlib.redirect_stderr(io.StringIO()):
                    result = SMOKE.run_smoke(bundle, CANDIDATE, SOURCE_SHA, "prd-13-test-cleanup")
            self.check(result == 1, "cleanup failure blocks success")
            self.check(len(extracted) == 1 and not Path(extracted[0]).exists(), "cleanup failure leaves no extracted binary")

    def run(self) -> None:
        self.arguments_are_bounded()
        self.valid_bundle_extracts_with_exact_identity()
        self.verifier_identity_mismatch_rejects_before_extract()
        self.malformed_archives_are_rejected()
        self.digest_size_and_file_type_are_verified()
        self.verifier_to_extractor_change_is_rejected()
        self.archive_change_during_copy_is_rejected_and_removed()
        self.runtime_uses_only_fixed_local_runner_and_cleans_extract()
        self.occupied_run_id_blocks_before_start()
        self.runner_failure_is_preserved_and_cleaned()
        self.cleanup_failure_overrides_success()
        print(f"local build bundle smoke fixtures: {self.passed} passed")


if __name__ == "__main__":
    LocalBuildBundleSmokeFixtures().run()

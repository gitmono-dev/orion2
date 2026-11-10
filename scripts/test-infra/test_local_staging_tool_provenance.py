#!/usr/bin/env python3
"""Offline success and failure fixtures for local staging tool provenance."""

from __future__ import annotations

import hashlib
import os
from pathlib import Path
import stat
import subprocess
import tempfile
import unittest

from local_staging_tool_provenance import (
    COMPONENT,
    SCHEMA,
    SOURCE_MEMBERS,
    StagingToolError,
    create_expected_record,
    source_snapshot,
    verify_expected_record,
    write_actual_record,
)


class LocalStagingToolProvenanceTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temporary = tempfile.TemporaryDirectory(prefix="orion2-prd-107-")
        self.base = Path(self.temporary.name).resolve()
        self.root = self.base / "tool"
        self.output = self.base / "records"
        self.output.mkdir(mode=0o700)
        self.run_id = "prd-107-fixture"
        for relative in SOURCE_MEMBERS:
            path = self.root / relative
            path.parent.mkdir(parents=True, exist_ok=True)
            if relative.endswith("with-staging-tool.sh") or relative.endswith(
                "local_staging_tool_provenance.py"
            ):
                path.write_bytes(Path(__file__).resolve().parents[2].joinpath(relative).read_bytes())
            else:
                path.write_text(
                    "#!/usr/bin/env bash\nset -euo pipefail\nprintf '%s\\n' \"$1\" > \"${RUN_ID}-smoke-executed\"\n",
                    encoding="utf-8",
                )
            path.chmod(0o700)
        self.record, self.members = create_expected_record(
            self.root, self.run_id, self.output
        )

    def tearDown(self) -> None:
        for current, directories, files in os.walk(self.base, topdown=False):
            for name in files:
                path = Path(current) / name
                if not path.is_symlink():
                    path.chmod(0o600)
            for name in directories:
                (Path(current) / name).chmod(0o700)
        self.temporary.cleanup()

    def assert_rejected(self, reason: str, function, *args) -> None:
        with self.assertRaises(StagingToolError) as error:
            function(*args)
        self.assertEqual(error.exception.args[0], reason)

    def test_success_binds_member_digests_paths_and_readback(self) -> None:
        self.assertEqual(verify_expected_record(self.root, self.run_id, self.record), self.members)
        path = write_actual_record(
            self.root, self.run_id, self.output, self.record, ["protocol"]
        )
        content = path.read_text(encoding="utf-8")
        self.assertIn(f'"component":"{COMPONENT}"', content)
        self.assertIn(f'"schema":"{SCHEMA}"', content)
        self.assertIn('"smoke_arguments":["protocol"]', content)
        self.assertIn(str(self.root / SOURCE_MEMBERS[0]), content)
        self.assertEqual(stat.S_IMODE(path.stat().st_mode), 0o600)
        for member in self.members:
            self.assertEqual(len(member["sha256"]), 64)

    def test_relative_and_symlink_roots_are_rejected(self) -> None:
        self.assert_rejected("invalid-staging-tool-root", source_snapshot, Path("relative"))
        alias = self.base / "alias"
        alias.symlink_to(self.root, target_is_directory=True)
        self.assert_rejected("invalid-staging-tool-root", verify_expected_record, alias, self.run_id, self.record)

    def test_symlink_ancestor_is_rejected(self) -> None:
        alias = self.base / "ancestor"
        alias.symlink_to(self.base, target_is_directory=True)
        self.assert_rejected("invalid-staging-tool-root", source_snapshot, alias / "tool")

    def test_changed_smoke_is_rejected_before_actual_record(self) -> None:
        (self.root / SOURCE_MEMBERS[0]).write_text("changed\n", encoding="utf-8")
        self.assert_rejected("staging-tool-provenance-mismatch", verify_expected_record, self.root, self.run_id, self.record)
        self.assertFalse((self.output / self.run_id / "provenance.json").exists())

    def test_changed_helper_is_rejected(self) -> None:
        (self.root / SOURCE_MEMBERS[1]).write_text("changed\n", encoding="utf-8")
        self.assert_rejected("staging-tool-provenance-mismatch", verify_expected_record, self.root, self.run_id, self.record)

    def test_symlink_and_missing_sources_are_rejected(self) -> None:
        smoke = self.root / SOURCE_MEMBERS[0]
        smoke.unlink()
        smoke.symlink_to(self.root / SOURCE_MEMBERS[1])
        self.assert_rejected("symlink-staging-tool-source", verify_expected_record, self.root, self.run_id, self.record)
        smoke.unlink()
        self.assert_rejected("missing-staging-tool-source", verify_expected_record, self.root, self.run_id, self.record)

    def test_non_regular_and_non_executable_sources_are_rejected(self) -> None:
        smoke = self.root / SOURCE_MEMBERS[0]
        smoke.unlink()
        smoke.mkdir()
        self.assert_rejected("invalid-staging-tool-file", source_snapshot, self.root)
        smoke.rmdir()
        smoke.write_text("fixture\n", encoding="utf-8")
        smoke.chmod(0o600)
        self.assert_rejected("staging-tool-not-executable", source_snapshot, self.root)

    def test_wrong_run_id_and_malformed_record_are_rejected(self) -> None:
        self.assert_rejected("invalid-run-id", verify_expected_record, self.root, "BAD_RUN", self.record)
        self.record.write_text("{not-json}\n", encoding="utf-8")
        self.assert_rejected("invalid-staging-record-json", verify_expected_record, self.root, self.run_id, self.record)

    def test_public_and_symlink_expected_records_are_rejected(self) -> None:
        self.record.chmod(0o644)
        self.assert_rejected("invalid-staging-record", verify_expected_record, self.root, self.run_id, self.record)
        self.record.unlink()
        self.record.symlink_to(self.output / self.run_id / "missing")
        self.assert_rejected("invalid-staging-record", verify_expected_record, self.root, self.run_id, self.record)

    def test_record_cannot_be_overwritten(self) -> None:
        path = write_actual_record(self.root, self.run_id, self.output, self.record, [])
        self.assert_rejected("staging-record-create", write_actual_record, self.root, self.run_id, self.output, self.record, [])
        self.assertTrue(path.is_file())

    def test_expected_record_is_no_replace(self) -> None:
        other = self.base / "other"
        other.mkdir(mode=0o700)
        create_expected_record(self.root, self.run_id, other)
        with self.assertRaises(FileExistsError):
            create_expected_record(self.root, self.run_id, other)

    def test_member_sha_matches_independent_hash(self) -> None:
        for member in source_snapshot(self.root):
            digest = hashlib.sha256((self.root / member["path"]).read_bytes()).hexdigest()
            self.assertEqual(member["sha256"], digest)

    def run_helper(self, *args: str) -> subprocess.CompletedProcess[str]:
        environment = os.environ.copy()
        environment.update(
            RUN_ID=self.run_id,
            ORION_STAGING_RECORD_ROOT=str(self.output),
            PYTHONDONTWRITEBYTECODE="1",
        )
        return subprocess.run(
            [
                str(self.root / SOURCE_MEMBERS[1]),
                "--root",
                str(self.root),
                "--expected-record",
                str(self.record),
                "--",
                *args,
            ],
            cwd=self.base,
            env=environment,
            check=False,
            capture_output=True,
            text=True,
        )

    def test_wrapper_executes_verified_smoke_then_writes_and_reads_record(self) -> None:
        result = self.run_helper("protocol")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual((self.base / f"{self.run_id}-smoke-executed").read_text(), "protocol\n")
        self.assertTrue((self.output / self.run_id / "provenance.json").is_file())
        self.assertIn("local staging tool provenance ok", result.stdout)

    def test_wrapper_rejects_mismatch_without_executing_smoke(self) -> None:
        (self.root / SOURCE_MEMBERS[0]).write_text("changed\n", encoding="utf-8")
        result = self.run_helper("protocol")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("staging-tool-provenance-mismatch", result.stderr)
        self.assertFalse((self.base / f"{self.run_id}-smoke-executed").exists())

    def test_wrapper_rejects_invalid_mode_without_executing_smoke(self) -> None:
        result = self.run_helper("invalid")
        self.assertEqual(result.returncode, 2)
        self.assertFalse((self.base / f"{self.run_id}-smoke-executed").exists())

    def test_wrapper_does_not_write_record_when_smoke_fails(self) -> None:
        (self.root / SOURCE_MEMBERS[0]).write_text("#!/usr/bin/env bash\nexit 17\n", encoding="utf-8")
        # Re-seal the altered test-only smoke through the independent producer.
        failure_output = self.base / "failure-records"
        failure_output.mkdir(mode=0o700)
        failure_record, _ = create_expected_record(self.root, "prd-107-failure", failure_output)
        self.record = failure_record
        self.run_id = "prd-107-failure"
        result = self.run_helper("protocol")
        self.assertEqual(result.returncode, 17)
        self.assertFalse((failure_output / self.run_id / "provenance.json").exists())


if __name__ == "__main__":
    unittest.main(verbosity=2)

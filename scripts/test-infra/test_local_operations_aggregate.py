#!/usr/bin/env python3
"""Offline fixtures for local operations aggregate registration and exits."""

from __future__ import annotations

import io
import subprocess
import sys
import unittest
from pathlib import Path
from unittest.mock import Mock

from local_operations_aggregate import (
    FIXTURE_SCRIPTS,
    SCRIPT_ROOT,
    main,
    run_fixture_aggregate,
)


class LocalOperationsAggregateTests(unittest.TestCase):
    def test_registers_each_independent_fixture_once_in_dependency_order(self) -> None:
        self.assertEqual(
            FIXTURE_SCRIPTS,
            (
                "test_local_operations_run_selection.py",
                "test_local_operations_wait.py",
                "test_local_operations_record.py",
                "test_local_operations_root.py",
                "test_local_operations_fixed_root.py",
            ),
        )
        self.assertEqual(len(FIXTURE_SCRIPTS), len(set(FIXTURE_SCRIPTS)))

    def test_each_fixture_runs_in_a_separate_child_with_canonical_cwd(self) -> None:
        runner = Mock(
            side_effect=[
                subprocess.CompletedProcess([], 0),
                subprocess.CompletedProcess([], 0),
                subprocess.CompletedProcess([], 0),
                subprocess.CompletedProcess([], 0),
                subprocess.CompletedProcess([], 0),
            ]
        )
        results = run_fixture_aggregate(runner=runner)

        self.assertEqual(results, tuple((name, 0) for name in FIXTURE_SCRIPTS))
        self.assertEqual(runner.call_count, 5)
        for call, name in zip(runner.call_args_list, FIXTURE_SCRIPTS, strict=True):
            args, kwargs = call
            self.assertEqual(args[0][0], sys.executable)
            self.assertEqual(Path(args[0][1]), SCRIPT_ROOT / name)
            self.assertEqual(kwargs, {"cwd": SCRIPT_ROOT, "check": False})

    def test_any_child_failure_makes_the_aggregate_fail_after_all_groups_run(self) -> None:
        runner = Mock(
            side_effect=[
                subprocess.CompletedProcess([], 0),
                subprocess.CompletedProcess([], 23),
                subprocess.CompletedProcess([], 0),
                subprocess.CompletedProcess([], 0),
                subprocess.CompletedProcess([], 0),
            ]
        )
        output = io.StringIO()
        result = main(runner=runner, output=output)

        self.assertEqual(result, 1)
        self.assertEqual(runner.call_count, 5)
        self.assertIn("groups=5 failed=1", output.getvalue())
        self.assertIn("test_local_operations_wait.py: exit_code=23", output.getvalue())

    def test_integration_registers_one_aggregate_step(self) -> None:
        runner = (SCRIPT_ROOT.parent / "ci" / "run-integration.sh").read_text(
            encoding="utf-8"
        )
        expected = (
            'run_step local-operations-fixtures python3 '
            '"${ROOT}/scripts/test-infra/local_operations_aggregate.py"'
        )
        self.assertEqual(runner.count(expected), 1)
        for suffix in ("run-selection", "wait", "record", "root", "fixed-root"):
            self.assertNotIn(f"run_step local-operations-{suffix}-fixtures", runner)


if __name__ == "__main__":
    unittest.main(verbosity=2)

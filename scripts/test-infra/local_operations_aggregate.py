"""Run local operations fixtures as isolated child processes."""

from __future__ import annotations

import subprocess
import sys
from collections.abc import Callable
from pathlib import Path
from typing import TextIO


SCRIPT_ROOT = Path(__file__).resolve().parent
FIXTURE_SCRIPTS = (
    "test_local_operations_run_selection.py",
    "test_local_operations_wait.py",
    "test_local_operations_record.py",
    "test_local_operations_root.py",
    "test_local_operations_fixed_root.py",
)


def run_fixture_aggregate(
    *,
    runner: Callable[..., subprocess.CompletedProcess[bytes]] | None = None,
    script_root: Path = SCRIPT_ROOT,
) -> tuple[tuple[str, int], ...]:
    """Run each registered fixture once and return its independent exit code."""
    run = subprocess.run if runner is None else runner
    root = script_root.resolve(strict=True)
    if len(set(FIXTURE_SCRIPTS)) != len(FIXTURE_SCRIPTS):
        raise ValueError("duplicate-fixture")

    results: list[tuple[str, int]] = []
    for name in FIXTURE_SCRIPTS:
        fixture = root / name
        try:
            result = run(
                [sys.executable, str(fixture)],
                cwd=root,
                check=False,
            )
            returncode = result.returncode
        except OSError:
            returncode = 127
        results.append((name, returncode))
    return tuple(results)


def main(
    *,
    runner: Callable[..., subprocess.CompletedProcess[bytes]] | None = None,
    script_root: Path = SCRIPT_ROOT,
    output: TextIO | None = None,
) -> int:
    stream = sys.stdout if output is None else output
    results = run_fixture_aggregate(runner=runner, script_root=script_root)
    for name, returncode in results:
        print(f"local operations fixture {name}: exit_code={returncode}", file=stream)
    failures = sum(returncode != 0 for _, returncode in results)
    print(
        f"local operations aggregate: groups={len(results)} failed={failures}",
        file=stream,
    )
    return 1 if failures else 0


if __name__ == "__main__":
    raise SystemExit(main())

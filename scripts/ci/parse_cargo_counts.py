#!/usr/bin/env python3
"""Parse rustc libtest summaries. Zero-match logs are a failure."""

from __future__ import annotations

import argparse
import json
import re
import sys
from pathlib import Path

RUNNING = re.compile(r"^running (\d+) tests?\s*$", re.MULTILINE)
RESULT = re.compile(
    r"^test result: (ok|FAILED)\. (\d+) passed; (\d+) failed; (\d+) ignored",
    re.MULTILINE,
)


def parse(text: str) -> dict[str, int | str]:
    running = [int(match.group(1)) for match in RUNNING.finditer(text)]
    results = list(RESULT.finditer(text))
    if not running or not results:
        raise SystemExit("no cargo test summary; zero-match is a failure")
    if any(count == 0 for count in running) and not any(count > 0 for count in running):
        raise SystemExit("running 0 tests is a failure")
    passed = sum(int(match.group(2)) for match in results)
    failed = sum(int(match.group(3)) for match in results)
    ignored = sum(int(match.group(4)) for match in results)
    status = "FAILED" if any(match.group(1) == "FAILED" for match in results) else "ok"
    if passed == 0:
        raise SystemExit("0 passed is a failure")
    return {
        "status": status,
        "passed": passed,
        "failed": failed,
        "ignored": ignored,
        "running_max": max(running),
    }


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("log")
    parser.add_argument("--name")
    parser.add_argument("--json", action="store_true")
    args = parser.parse_args()
    text = Path(args.log).read_text(encoding="utf-8", errors="replace")
    summary = parse(text)
    if args.name:
        summary["name"] = args.name
    if args.json:
        json.dump(summary, sys.stdout, indent=2)
        sys.stdout.write("\n")
    else:
        print(f"{summary['passed']} passed")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

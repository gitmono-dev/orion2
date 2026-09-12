#!/usr/bin/env python3
"""Redact known test-only secrets from evidence text."""

from __future__ import annotations

import argparse
import sys
from pathlib import Path

PLACEHOLDER = "[REDACTED]"

FIXED = (
    "pt01-fixture-secret-value",
    "orion2-test-only-pg-password",
    "orion2testaccess",
    "orion2testsecret12",
)


def secrets_from_env_example(root: Path) -> list[str]:
    path = root / ".env.test.example"
    found: list[str] = []
    if not path.is_file():
        return found
    for line in path.read_text(encoding="utf-8").splitlines():
        if not line or line.startswith("#") or "=" not in line:
            continue
        value = line.split("=", 1)[1]
        if value:
            found.append(value)
    return found


def redact(text: str, extra: list[str]) -> str:
    tokens = sorted({*FIXED, *extra}, key=len, reverse=True)
    for token in tokens:
        text = text.replace(token, PLACEHOLDER)
    return text


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--root", type=Path, default=Path.cwd())
    parser.add_argument("paths", nargs="*")
    args = parser.parse_args()
    extra = secrets_from_env_example(args.root)
    if args.paths:
        for path in args.paths:
            target = Path(path)
            text = target.read_text(encoding="utf-8", errors="replace")
            target.write_text(redact(text, extra), encoding="utf-8")
        return 0
    sys.stdout.write(redact(sys.stdin.read(), extra))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

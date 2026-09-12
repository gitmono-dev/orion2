#!/usr/bin/env python3
"""Compare effective ignore rules between .gitignore and .libraignore.

Effective rules are the original rule text in file order, skipping empty
lines and lines that start with `#`. The checker does not sort, dedupe, or
remove semantically meaningful whitespace. Escapes and `!` exceptions are
compared as written.
"""

from __future__ import annotations

import argparse
import sys
from pathlib import Path


def effective_rules(text: str) -> list[str]:
    rules: list[str] = []
    for raw in text.splitlines():
        if raw == "":
            continue
        if raw.startswith("#"):
            continue
        rules.append(raw)
    return rules


def load_rules(path: Path) -> list[str]:
    return effective_rules(path.read_text(encoding="utf-8"))


def compare_rules(git_rules: list[str], libra_rules: list[str]) -> list[str]:
    diffs: list[str] = []
    limit = max(len(git_rules), len(libra_rules))
    for index in range(limit):
        git_rule = git_rules[index] if index < len(git_rules) else "<missing>"
        libra_rule = libra_rules[index] if index < len(libra_rules) else "<missing>"
        if git_rule != libra_rule:
            diffs.append(f"index {index}: gitignore={git_rule!r} libraignore={libra_rule!r}")
    return diffs


def check_root(root: Path) -> int:
    gitignore = root / ".gitignore"
    libraignore = root / ".libraignore"
    missing = [str(path) for path in (gitignore, libraignore) if not path.is_file()]
    if missing:
        print("missing ignore file(s): " + ", ".join(missing), file=sys.stderr)
        return 2

    diffs = compare_rules(load_rules(gitignore), load_rules(libraignore))
    if diffs:
        print(
            "effective ignore rules differ between .gitignore and .libraignore:",
            file=sys.stderr,
        )
        for diff in diffs:
            print(f"  {diff}", file=sys.stderr)
        return 1
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Fail if .gitignore and .libraignore effective rules differ"
    )
    parser.add_argument(
        "--root",
        type=Path,
        default=Path.cwd(),
        help="repository root containing .gitignore and .libraignore",
    )
    args = parser.parse_args()
    return check_root(args.root.resolve())


if __name__ == "__main__":
    sys.exit(main())

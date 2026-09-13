#!/usr/bin/env python3
"""Fail if working tree or staged diffs contain merge conflict markers.

Scans paths from `libra diff --name-only` and `libra diff --staged --name-only`.
Unstaged paths are read from the working tree. Staged paths are read from the
index blob (`libra show :<path>`), not the possibly-cleaned working tree.
Libra has no `diff --check`; this script is the repository equivalent.
"""

from __future__ import annotations

import argparse
import subprocess
import sys
from pathlib import Path


MARKERS = ("<<<<<<<", ">>>>>>>", "=======", "|||||||")


def run_name_only(root: Path, extra: list[str]) -> list[str]:
    command = ["libra", "diff", "--name-only", *extra]
    completed = subprocess.run(
        command,
        cwd=root,
        check=False,
        capture_output=True,
        text=True,
    )
    if completed.returncode != 0:
        sys.stderr.write(
            f"{' '.join(command)} failed ({completed.returncode}): {completed.stderr}"
        )
        raise SystemExit(2)
    names = []
    for line in completed.stdout.splitlines():
        name = line.strip()
        if name:
            names.append(name)
    return names


def scan_text(label: str, text: str) -> list[str]:
    hits: list[str] = []
    for lineno, line in enumerate(text.splitlines(), start=1):
        stripped = line.lstrip()
        if stripped.startswith(MARKERS):
            hits.append(f"{label}:{lineno}: {stripped[:40]}")
    return hits


def scan_working_tree(root: Path, name: str) -> list[str]:
    path = root / name
    if not path.is_file():
        return []
    try:
        text = path.read_text(encoding="utf-8")
    except UnicodeDecodeError:
        return []
    except OSError as err:
        sys.stderr.write(f"cannot read {path}: {err}\n")
        raise SystemExit(2) from err
    return scan_text(str(path), text)


def scan_staged(root: Path, name: str) -> list[str]:
    completed = subprocess.run(
        ["libra", "show", f":{name}"],
        cwd=root,
        check=False,
        capture_output=True,
        text=True,
    )
    if completed.returncode != 0:
        sys.stderr.write(
            f"libra show :{name} failed ({completed.returncode}): {completed.stderr}"
        )
        raise SystemExit(2)
    try:
        text = completed.stdout
        text.encode("utf-8")
    except UnicodeDecodeError:
        return []
    return scan_text(f":{name}", text)


def check_root(root: Path) -> int:
    unstaged = run_name_only(root, [])
    staged = run_name_only(root, ["--staged"])
    hits: list[str] = []
    for name in unstaged:
        hits.extend(scan_working_tree(root, name))
    for name in staged:
        hits.extend(scan_staged(root, name))
    if hits:
        print("conflict markers found:", file=sys.stderr)
        for hit in hits:
            print(f"  {hit}", file=sys.stderr)
        return 1
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Fail if libra unstaged or staged diffs contain conflict markers"
    )
    parser.add_argument(
        "--root",
        type=Path,
        default=Path.cwd(),
        help="repository root",
    )
    args = parser.parse_args()
    return check_root(args.root.resolve())


if __name__ == "__main__":
    sys.exit(main())

#!/usr/bin/env python3
"""Fail when tracked tooling names a Git ref namespace outside the authority.

Hidden refs accumulate because nothing reads or retires them: on 2026-12-12
the primary checkout held 2,056 refs/preserved, 184 refs/archive and 11
refs/harvest refs, against 134 branches. Branches, remote-tracking and
tag refs, the queue and Linux VM transport have owners. A tool
that needs a new namespace extends `ALLOWED` here with its retirement path.

The finder is `git grep` over tracked Python under tools/ and src/molt/; the
decision is an AST read of string literals and the literal head of f-strings.
Standard library only.
"""

from __future__ import annotations

import ast
import subprocess
import sys
from pathlib import Path

# One host-owned tip per guest transfer name, retired with that stream
# or its guest clone (docs/OPERATIONS.md, Moving commits in).
LINUX_VM_NAMESPACE = "refs/molt/linux-vm/"

ALLOWED = (
    "refs/heads",
    "refs/remotes/",
    "refs/tags/",
    "refs/molt/last-green",
    LINUX_VM_NAMESPACE,
    # Read only: the hosted CI merge ref GitHub publishes for a pull request.
    "refs/pull/",
)
SCOPE = ("tools/*.py", "tools/**/*.py", "src/molt/*.py", "src/molt/**/*.py")


def _literal_heads(tree: ast.AST) -> set[tuple[int, str]]:
    heads = set()
    for node in ast.walk(tree):
        if isinstance(node, ast.Constant) and isinstance(node.value, str):
            heads.add((node.lineno, node.value))
        elif isinstance(node, ast.JoinedStr) and node.values:
            first = node.values[0]
            if isinstance(first, ast.Constant) and isinstance(first.value, str):
                heads.add((node.lineno, first.value))
    return heads


def violations(repo: Path) -> list[str]:
    found = subprocess.run(
        ["git", "-C", str(repo), "grep", "-l", "-I", "-F", "refs/", "--", *SCOPE],
        capture_output=True,
        text=True,
        check=False,
        encoding="utf-8",
    )
    if found.returncode not in (0, 1):
        raise SystemExit(f"git grep failed: {found.stderr.strip()}")
    bad = []
    for rel in found.stdout.split():
        if rel == "tools/check_ref_namespaces.py":
            continue
        tree = ast.parse((repo / rel).read_text(encoding="utf-8"), filename=rel)
        for line, text in sorted(_literal_heads(tree)):
            if text.startswith("refs/") and not text.startswith(ALLOWED):
                bad.append(f"{rel}:{line}: {text.split()[0][:60]}")
    return bad


def main() -> int:
    repo = Path(__file__).resolve().parent.parent
    bad = violations(repo)
    for entry in bad:
        print(f"ref outside the owned namespaces: {entry}", file=sys.stderr)
    return 1 if bad else 0


if __name__ == "__main__":
    raise SystemExit(main())

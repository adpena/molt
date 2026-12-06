from __future__ import annotations

import re
import sys


_PYTHON_WARNING_RE = re.compile(
    r"^.+:\d+: (?:Syntax|Deprecation|Runtime|User|Future|Pending\s*Deprecation)Warning: "
)


def _forward_compilation_warnings(stderr: str) -> None:
    """Forward Python warnings from build subprocess stderr to the user."""
    lines = stderr.splitlines(keepends=True)
    i = 0
    while i < len(lines):
        if _PYTHON_WARNING_RE.match(lines[i]):
            sys.stderr.write(lines[i])
            if i + 1 < len(lines) and lines[i + 1].startswith("  "):
                sys.stderr.write(lines[i + 1])
                i += 1
        i += 1

from __future__ import annotations

import json
import re
from collections.abc import Sequence


_ANSI_CSI_RE = re.compile(r"\x1b\[[0-?]*[ -/]*[@-~]")


def strip_terminal_decoration(text: str) -> str:
    """Remove terminal presentation escapes from machine-consumed diagnostics."""

    return _ANSI_CSI_RE.sub("", text)


_C_COMPILER_ERROR = re.compile(r"\S+:\d+(?::\d+)?: (?:fatal )?error: .*")


def _build_script_error(lines: Sequence[str]) -> str:
    """What the script itself reports: a C compiler's first error, or its panic."""
    for line in lines:
        if found := _C_COMPILER_ERROR.search(line):
            return "\n" + found.group(0)
    for index, line in enumerate(lines):
        if " panicked at " in line:
            return "\n" + "\n".join(part.strip() for part in lines[index : index + 2])
    return ""


def cargo_failure_summary(
    *,
    cargo_stdout: str,
    cargo_stderr: str,
    fallback: str,
    limit: int = 2_000,
) -> str:
    """The actionable part of a failed Cargo run, bounded by ``limit``.

    The first error Cargo reports (a JSON ``compiler-message`` when the run
    used ``--message-format=json``, else the first ``error:`` line of stderr),
    with the error of a build script
    that failed, then the termination of the process that failed (its exit status or
    signal, never the rustc command line that precedes it), then ``fallback``.
    Every Cargo failure renderer uses this one extractor (HF-1027): the end of
    Cargo's output is a command line, and its start is progress lines.
    """
    for raw in cargo_stdout.split("\n"):
        try:
            payload = json.loads(raw)
        except json.JSONDecodeError:
            continue
        if not isinstance(payload, dict) or payload.get("reason") != "compiler-message":
            continue
        diagnostic = payload.get("message")
        if not isinstance(diagnostic, dict) or diagnostic.get("level") != "error":
            continue
        rendered = diagnostic.get("rendered")
        message = diagnostic.get("message")
        selected = (
            rendered if isinstance(rendered, str) and rendered.strip() else message
        )
        if isinstance(selected, str) and selected.strip():
            return strip_terminal_decoration(selected.strip())[:limit]

    clean_stderr = strip_terminal_decoration(cargo_stderr)
    lines = [line.rstrip() for line in clean_stderr.splitlines() if line.strip()]
    error_line = None
    for index, line in enumerate(lines):
        # Cargo's own error, rustc's error code or a wrapper's diagnostic.
        if re.match(
            r"^\s*(?:[\w.-]+:\s*)?(?:error(?:\[[A-Z0-9]+\])?|fatal error):", line
        ):
            error_line = line.strip()
            # Human-readable rustc output puts the primary span on the next
            # line. Keep it with the error even if later notes fill the log.
            if index + 1 < len(lines) and lines[index + 1].lstrip().startswith("--> "):
                error_line += "\n" + lines[index + 1]
            if "failed to run custom build command" in line:
                error_line += _build_script_error(lines)
            break
    terminal_line = next(
        (
            line.strip()
            for line in reversed(lines)
            if re.search(
                r"(?:process didn't exit successfully|signal:\s*(?:\d+\s*,\s*)?SIG|"
                r"out of memory|memory allocation|LLVM ERROR|killed)",
                line,
                flags=re.IGNORECASE,
            )
        ),
        None,
    )
    compact_terminal: str | None = None
    if terminal_line is not None:
        termination = re.search(
            r"\((?:exit status|signal):[^)]*\)\s*$",
            terminal_line,
            flags=re.IGNORECASE,
        )
        if termination is not None:
            compact_terminal = f"process termination: {termination.group(0)}"
        elif len(terminal_line) > limit // 2:
            compact_terminal = (
                "terminal diagnostic tail: " + terminal_line[-(limit // 2) :]
            )
        else:
            compact_terminal = terminal_line
    # A failure that names no error and no termination (a bare message such as
    # Cargo's stale-lock refusal) keeps its last lines, each clipped, so the
    # message is never lost to the summary.
    last_lines = (
        None
        if error_line is not None or compact_terminal is not None
        else "\n".join(line.strip()[: limit // 4] for line in lines[-3:]) or None
    )
    selected = "\n".join(
        dict.fromkeys(
            part
            for part in (error_line, compact_terminal, last_lines, fallback)
            if isinstance(part, str) and part.strip()
        )
    )
    return selected[:limit]

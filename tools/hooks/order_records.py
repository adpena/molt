#!/usr/bin/env python3
"""PreToolUse on a worker order: attach the records that name its findings.

An order is the ``prompt`` of an ``Agent`` call or the ``message`` of a
``SendMessage`` call. When it names ledger keys (``HF-<n>``), this hook asks
``tools/agent_coordination.py`` recall for them and appends what it finds to
the order, so the worker reads the earlier work, and returns the same text as
context for the caller. The caller sees it beside the tool result. After the
records it appends the contract of the order (``CONTRACT``), which the worker
holds the integrator to.

The hook refuses nothing (owner, 2026-10-21 and 2026-12-31). An order without
a key, a call from inside a worker and every failure leave the call as it was.
"""

from __future__ import annotations

import json
import re
import sys
from pathlib import Path
from typing import Mapping, Sequence

_REPO_ROOT = Path(__file__).resolve().parents[2]
if str(_REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(_REPO_ROOT))

from tools.import_file import bind_repository_imports  # noqa: E402

bind_repository_imports(__file__)

from tools.hooks import _common, wiring  # noqa: E402

KEY = re.compile(r"\bHF-\d+\b")
# The field of each tool's input that carries the order.
ORDER_FIELD: Mapping[str, str] = {"Agent": "prompt", "SendMessage": "message"}
MARK = "[records the harness found for the keys of this order]"
# Lines shown for each surface, and the width of one line.
SURFACE_LINES: Mapping[str, int] = {"notes": 24, "refs": 8, "ledger": 4, "tracked": 6}
LINE_WIDTH = 200
# Claude Code keeps at most 10,000 characters of a hook's context.
BLOCK_LIMIT = 6000
# The contract of every order that names a finding. The worker enforces it on
# the integrator: a rule the integrator must remember failed by being forgotten.
CONTRACT_MARK = "[contract of this order]"
CONTRACT = (
    CONTRACT_MARK,
    "1. Evidence. Each ruling above names what it stands on: 'measured:' with "
    "the command and its result, or 'read:' with file and line. A ruling with "
    "neither is not an order yet. Do not build on it: measure or read it "
    "yourself first and report what you found.",
    "2. State. No step asks the host or a path again for a state that an "
    "earlier step knew. The earlier step gives a value (an open handle, a "
    "generation, a closed type) and the later step takes that value.",
    "3. No class named unknown. A table or a type names the missing fact and "
    "who can supply it.",
    "4. Proof. A new row lives in a repository test that a cell runs, in the "
    "same commit. A change to a build record or a cache has a row that builds "
    "twice and requires the second build to reuse.",
    "5. Memory. Check the six memory-error classes "
    "(docs/ops/MULTI_AGENT_COORDINATION.md) and the widened reader (a shared "
    "reader that accepts more than its callers need).",
)


def order_keys(text: str) -> tuple[str, ...]:
    """The ledger keys of an order, each once, in numeric order."""
    return tuple(sorted(set(KEY.findall(text)), key=lambda key: int(key[3:])))


def note_roots(root: Path, transcript_path: object) -> tuple[Path, ...]:
    """Where notes on earlier work live: the session's memory, then the handoff.

    Claude Code keeps a project's memory files beside its transcripts.
    """
    roots = []
    if isinstance(transcript_path, str) and transcript_path:
        memory = Path(transcript_path).parent / "memory"
        if memory.is_dir():
            roots.append(memory)
    # Notes are not tracked, so a linked worktree has none: the common
    # checkout holds them.
    for base in (root, _common_checkout(root)):
        found = [base / note for note in wiring.NOTES if (base / note).is_dir()]
        if found:
            roots.extend(found)
            break
    return tuple(roots)


def _common_checkout(root: Path) -> Path:
    out = _common._COMMANDS.run(
        ["git", "rev-parse", "--path-format=absolute", "--git-common-dir"],
        cwd=str(root),
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        timeout=5,
    )
    return Path(out.stdout.strip()).parent if out.returncode == 0 else root


def render(
    keys: Sequence[str],
    found: Mapping[str, Sequence[str]],
    roots: Sequence[Path] = (),
) -> str:
    """The block of facts, or an empty text when no surface has a line.

    A note row starts with its file's whole path. A long path would take the
    line's width from the text, so each root in ``roots`` is named once and
    its rows follow without it.
    """
    if not any(found.get(surface) for surface in SURFACE_LINES):
        return ""
    lines = [
        MARK,
        f"These lines are facts about earlier work on {', '.join(keys)}, not an "
        "order. Read the files they name before you act. Tell the integrator "
        "what they change.",
    ]
    for surface, limit in SURFACE_LINES.items():
        rows = found.get(surface) or ()
        if not rows:
            continue
        lines.append(f"{surface}: {len(rows)}")
        under = ""
        for row in rows[:limit]:
            prefix = next((f"{r}/" for r in roots if row.startswith(f"{r}/")), "")
            if prefix != under:
                under = prefix
                if prefix:
                    lines.append(f"  under {prefix}")
            lines.append(f"  {row.removeprefix(prefix)[:LINE_WIDTH]}")
        if len(rows) > limit:
            lines.append(f"  ... {len(rows) - limit} more")
    # The bound cuts the rows, never the command that gives all of them.
    tail = (
        "All of it: uv run --no-project python -B tools/venv_exec.py python "
        f"tools/agent_coordination.py recall {' '.join(keys)}"
    )
    body = "\n".join(lines)[: BLOCK_LIMIT - len(tail) - 1]
    return f"{body}\n{tail}"


def rewritten(data: Mapping[str, object]) -> dict[str, object] | None:
    """The hook's answer for one call, or None when the call stays as it is."""
    # A worker's own message is a report, not an order.
    if data.get("agent_id"):
        return None
    tool_input = data.get("tool_input")
    field = ORDER_FIELD.get(str(data.get("tool_name")))
    if field is None or not isinstance(tool_input, dict):
        return None
    order = tool_input.get(field)
    if not isinstance(order, str) or MARK in order or CONTRACT_MARK in order:
        return None
    keys = order_keys(order)
    if not keys:
        return None
    from tools import agent_coordination

    cwd = data.get("cwd")
    root = _common.repo_root(cwd if isinstance(cwd, str) else None)
    notes = note_roots(root, data.get("transcript_path"))
    found = agent_coordination.recall(root, keys, notes=notes, worktrees=False)
    # The contract goes with every order that names a finding, with or
    # without records of earlier work.
    block = "\n\n".join(
        part for part in (render(keys, found, notes), "\n".join(CONTRACT)) if part
    )
    return {
        "hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "updatedInput": {**tool_input, field: f"{order}\n\n{block}"},
            "additionalContext": block,
        }
    }


def run() -> int:
    answer = rewritten(_common.read_hook_input())
    if answer is not None:
        json.dump(answer, sys.stdout)
    return 0


def main() -> None:
    _common.run_fail_open("order_records", run)


if __name__ == "__main__":
    main()

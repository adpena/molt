"""The Claude Code hook wiring: one declaration, projected into its consumers.

``HOOKS`` names each hook Claude Code starts: its event, its matcher, the
``tools/hooks/<hook>.py`` script and its timeout. ``tools/gen_claude_hooks.py``
projects it into ``.claude/settings.json``, which Claude Code reads; the tests
read this module, never the settings text. The hooks stay this small on
purpose (owner, 2026-10-21): a hook must never stop work, and each one costs
time on every event it runs for. The second hook (owner, 2026-12-31) attaches
the records of earlier work to a worker order; it refuses nothing.
"""

from __future__ import annotations

import json
from dataclasses import dataclass
from typing import Literal

HookEvent = Literal["SessionStart", "PreToolUse"]

SETTINGS_SCHEMA = "https://json.schemastore.org/claude-code-settings.json"
LAUNCHER = '"${CLAUDE_PROJECT_DIR}/tools/hooks/run.sh"'


@dataclass(frozen=True, slots=True)
class HookCommand:
    event: HookEvent
    matcher: str | None
    hook: str
    timeout_s: int

    @property
    def command(self) -> str:
        # `sh` on a missing file exits 127; the guard makes it a visible,
        # non-blocking exit 1 that names the missing launcher.
        missing = (
            f"molt hook {self.hook} did not run: "
            "no tools/hooks/run.sh in ${CLAUDE_PROJECT_DIR}"
        )
        return (
            f'[ -f {LAUNCHER} ] || {{ echo "{missing}" >&2; exit 1; }}; '
            f"sh {LAUNCHER} {self.hook}"
        )


HOOKS: tuple[HookCommand, ...] = (
    HookCommand("SessionStart", None, "session_digest", 15),
    # A matcher is a list of exact tool names: the two tools that carry an order.
    HookCommand("PreToolUse", "Agent|SendMessage", "order_records", 30),
)

# Directories of notes on earlier work that `order_records` searches, beside
# the session's own memory files. The ledger and the designs name this one.
NOTES: tuple[str, ...] = ("logs/agents/flagship-20261206/handoff-20261208",)


# Permissions are enforced by the session, independently of hook execution.
DENY: tuple[str, ...] = (
    "Bash(git push --force*)",
    "Bash(git push -f*)",
    "Bash(git push*--no-verify*)",
    "Bash(git commit*--no-verify*)",
    "Bash(git commit*--amend*)",
    "Bash(git update-ref*refs/molt/last-green*)",
    "Bash(sudo *)",
    "Bash(brew *)",
    "Bash(sample *)",
    "Bash(spindump*)",
    "Bash(xctrace*)",
    "Bash(dtrace*)",
    "Bash(fs_usage*)",
    "Bash(lldb*)",
    "Bash(gh workflow run*)",
    "Bash(gh run cancel*)",
    "Bash(gh secret*)",
    "Bash(gh run download*)",
    "Read(**/.env)",
    # The Python front end is frozen donor text (owner, 2026-12-23).
    "Edit(src/molt/frontend/**)",
    "Write(src/molt/frontend/**)",
    "Edit(src/molt/compiler_analysis/**)",
    "Write(src/molt/compiler_analysis/**)",
)


def settings_document() -> str:
    """The exact text of ``.claude/settings.json``."""
    events: dict[str, list[dict[str, object]]] = {}
    for hook in HOOKS:
        group: dict[str, object] = {}
        if hook.matcher is not None:
            group["matcher"] = hook.matcher
        group["hooks"] = [
            {"type": "command", "command": hook.command, "timeout": hook.timeout_s}
        ]
        events.setdefault(hook.event, []).append(group)
    document = {
        "$schema": SETTINGS_SCHEMA,
        "hooks": events,
        "permissions": {"deny": DENY},
    }
    return json.dumps(document, indent=2) + "\n"

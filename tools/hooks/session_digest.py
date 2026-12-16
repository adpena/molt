#!/usr/bin/env python3
"""SessionStart digest: the live facts a new session needs, read cheaply.

Claude Code injects this hook's stdout into a new session. The digest reports
only live facts that cost little to read, and it points at the authority that
owns everything else instead of restating it: ``AGENTS.md`` holds the rules,
``tools/agent_coordination.py context`` the lanes, records and claims,
``docs/agent/V1_HANDOFF_FINDINGS.md`` the work list, and the harness
loads the memory index itself. It reports:

  * where to start (those authorities);
  * where to look for generated speed and compiler latency;
  * the landing queue: pending requests and the newest results;
  * the proof queue's active runs;
  * the live worktree count against the drift gate's SPRAWL threshold.

Every section is guarded, and the whole digest runs under the fail-open
wrapper. It is the only hook (owner, 2026-10-21): no hook stops work.
"""

from __future__ import annotations

import io
import sys
from pathlib import Path

_REPO_ROOT = Path(__file__).resolve().parents[2]
if str(_REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(_REPO_ROOT))

from tools.import_file import bind_repository_imports  # noqa: E402

bind_repository_imports(__file__)

from tools.hooks import _common  # noqa: E402


RECENT_LANDING_RESULTS = 3


def _section_start(out: io.StringIO) -> None:
    out.write(
        "START: AGENTS.md. For unassigned work or reconciliation use `uv run --no-project "
        "python -B tools/venv_exec.py python tools/agent_coordination.py "
        "context`. Choose V1 work from "
        "docs/agent/V1_HANDOFF_FINDINGS.md.\n"
    )


def _section_perf(out: io.StringIO) -> None:
    out.write(
        "PERF: generated code uses the relevant stage in docs/design/foundation/call_anatomy.md. "
        "Compiler latency uses docs/design/rust_compiler_pipeline.md and the active ledger row.\n"
        "DESIGNS: before a storage, farm, landing or gate fix, read its owner and build its next "
        "slice: docs/design/storage_authority.md, docs/design/landing_queue.md, "
        "docs/design/presubmit_test_strategy.md. A brief names the section it builds.\n"
    )


def _section_landing_queue(out: io.StringIO, root: Path) -> None:
    from tools import molt_dev_queue as queue

    paths = queue.queue_paths(root)
    requests = queue.pending(paths)
    out.write(f"LANDING QUEUE: {len(requests)} pending")
    if requests:
        out.write(
            " ("
            + ", ".join(request.branch or request.head[:12] for request in requests)
            + ")"
        )
    out.write(".\n")
    activity = queue.queue_activity(paths, requests, limit=RECENT_LANDING_RESULTS)
    if activity.stall:
        out.write(activity.stall + "\n")
    for result in activity.recent:
        request = result["request"]
        stop = result.get("stop")
        reason = f" {stop['stage']} {stop['reason']}" if stop else ""
        out.write(
            f"  {queue.LandingStatus(result['status'])} "
            f"{request['branch'] or request['head'][:12]} at {result['recorded_at']}{reason}\n"
        )


def _section_proof_queue(out: io.StringIO, root: Path) -> None:
    count = _common.proof_queue_active_count(root)
    if count is None:
        out.write("PROOF QUEUE: status undeterminable.\n")
    else:
        out.write(f"PROOF QUEUE: {count} active row(s).\n")


def _section_worktrees(out: io.StringIO, root: Path) -> None:
    from tools import drift_harvest

    count = drift_harvest.live_worktree_count(root)
    limit = drift_harvest.MAX_LIVE_WORKTREES
    over = (
        "; over the threshold: `uv run python tools/drift_harvest.py "
        "--report`, then retire landed lanes"
        if count > limit
        else ""
    )
    out.write(f"WORKTREES: {count} live (SPRAWL threshold {limit}){over}.\n")


def run() -> int:
    data = _common.read_hook_input()
    cwd = data.get("cwd")
    root = _common.repo_root(cwd)

    out = io.StringIO()
    out.write("== molt session start ==\n")
    for name, section in (
        ("start", lambda: _section_start(out)),
        ("perf", lambda: _section_perf(out)),
        ("landing queue", lambda: _section_landing_queue(out, root)),
        ("proof queue", lambda: _section_proof_queue(out, root)),
        ("worktrees", lambda: _section_worktrees(out, root)),
    ):
        try:
            section()
        except Exception as exc:  # a bad section must not sink the digest
            out.write(f"  ({name} unavailable: {type(exc).__name__})\n")
            _common.log_error("session_digest", exc, root)
    sys.stdout.write(out.getvalue())
    return 0


def main() -> None:
    _common.run_fail_open("session_digest", run)


if __name__ == "__main__":
    main()

#!/usr/bin/env python3
"""The per-landing instruction signal: trigger, worker and store (HF-222 F1).

The postsubmit runner calls `request` from its pinned controller copy, which
holds tools/ and src/ but not bench/ or the measurement stack. So this module
imports nothing that measures: `request` only launches the detached worker,
and the worker (`signal`) only checks the instruction sandbox out at main's
tip and runs that checkout's own `perf_scoreboard.py instructions run`.
tools/perf_instructions.py owns measurement, records and verdicts;
tools/PERF_AUTHORITY.md owns the contract.
"""

from __future__ import annotations

import argparse
from collections.abc import Mapping, Sequence
import json
import os
from pathlib import Path
import sys
import tempfile
import time

_REPO_ROOT = Path(__file__).resolve().parents[1]
if str(_REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(_REPO_ROOT))

from tools.import_file import bind_repository_imports  # noqa: E402

bind_repository_imports(__file__)

# The inventory host the signal counts on (tools/cross_hosts.toml).
SIGNAL_HOST = "macmini"
# The hard stop of one signal run (design section 6: target 20 minutes).
SIGNAL_RUN_TIMEOUT_S = 45 * 60
# The detached supervisor's state directory, inside the store.
SIGNAL_STATE = "instruction-signal"
# The tier a per-landing run measures (perf_instructions.Tier.HOURLY).
SIGNAL_TIER = "hourly"


def _git(repo: Path, *argv: str) -> str:
    """One bounded Git command through the process-guard probe."""
    from molt.process_guard import run_completed_command

    result = run_completed_command(
        ["git", "-C", str(repo), *argv],
        memory_guard_prefix=None,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="strict",
        timeout=300,
        check=True,
    )
    return (result.stdout or "").strip()


def store_of(repo: Path) -> Path:
    """One repository's instruction store: its benchmark-evidence class,
    keyed by the repository's Git common directory, as the landing queue keys
    its receipts. The artifact root is shared by every repository on a host;
    the key keeps a test repository (or another clone) out of main's series.
    """
    from molt import custody_layout
    from molt.dx import storage_path

    directories = custody_layout.git_directories(repo)
    if directories is None:
        raise ValueError(f"{repo} is not a Git checkout; it has no instruction store")
    return (
        storage_path(repo, "benchmark-evidence", os.environ)
        / "instructions"
        / custody_layout.repository_storage_key(directories[1])
    )


def verdict_headline(payload: Mapping[str, object]) -> str:
    """A verdict's first line: tier, commit, status and base."""
    base = payload.get("base")
    return (
        f"instructions {payload['tier']} {str(payload['commit'])[:12]}: "
        f"{str(payload['status']).upper()} against "
        f"{(str(base) if base else 'no base')[:12]}"
    )


def latest_verdict_line(store: Path) -> str | None:
    """The newest stored verdict as one line, for `molt_dev.py queue status`."""
    verdicts = sorted(
        store.joinpath("verdicts").glob("*.json"),
        key=lambda path: path.stat().st_mtime,
    )
    if not verdicts:
        return None
    return verdict_headline(json.loads(verdicts[-1].read_text(encoding="utf-8")))


def instruction_sandbox(repo: Path) -> Path:
    """The signal's registered worktree: the landing sandbox's sibling."""
    from molt import custody_layout
    from molt.dx import storage_path

    common = Path(_git(repo, "rev-parse", "--path-format=absolute", "--git-common-dir"))
    landing = storage_path(repo, "landing-sandbox", os.environ, common_dir=common)
    return custody_layout.instruction_sandbox_path(common, landing_sandbox=landing)


def request(repo: Path) -> str:
    """Postsubmit's trigger: start the signal worker detached, never wait.

    The detached supervisor admits one live worker per state directory; a live
    worker takes main's newest head when its run ends, so a request while one
    runs is already served (invariant 5). Returns what happened, for the log.
    """
    from tools.detached_execution import launch_detached
    from tools.driver_errors import DriverError

    from molt.dx import bind_repo_src_pythonpath

    store = store_of(repo)
    store.mkdir(parents=True, exist_ok=True)
    # The caller's path names its own checkout's source; this file is the
    # pinned controller copy, whose source alone it may import.
    environment = dict(os.environ)
    bind_repo_src_pythonpath(_REPO_ROOT, environment)
    try:
        pid = launch_detached(
            store / SIGNAL_STATE,
            [
                sys.executable,
                "-B",
                str(Path(__file__).resolve()),
                "signal",
                "--repo",
                str(repo),
            ],
            cwd=repo,
            environment=environment,
            replace=True,
        )
    except DriverError as exc:
        return f"instruction signal already running ({exc})"
    return f"instruction signal started: pid {pid}"


def signal(repo: Path, *, host: str, store: Path | None) -> int:
    """Measure origin/main's tip on the signal host until the store holds it.

    The sandbox is one registered worktree, checked out detached at each tip;
    the tip's own tool and compiler measure the tip. Intermediate heads are
    skipped: a RED verdict lists every commit since its base as a suspect.
    """
    from molt.dx import bind_repo_src_pythonpath
    from tools import harness_memory_guard

    repo = repo.resolve()
    sandbox = instruction_sandbox(repo)
    store = store or store_of(repo)
    # The sandbox's own source is the complete import authority of its run;
    # this process's image and source path must not leak into it.
    child_env = {
        key: value
        for key, value in os.environ.items()
        if key not in ("VIRTUAL_ENV", "UV_PROJECT_ENVIRONMENT")
    }
    bind_repo_src_pythonpath(sandbox, child_env)
    measured: set[str] = set()
    while True:
        _git(repo, "fetch", "--quiet", "origin", "main")
        tip = _git(repo, "rev-parse", "refs/remotes/origin/main")
        if tip in measured:
            return 0
        if not sandbox.exists():
            _git(repo, "worktree", "add", "--detach", str(sandbox), tip)
        else:
            if _git(sandbox, "status", "--porcelain", "--untracked-files=no"):
                raise RuntimeError(
                    f"instruction sandbox {sandbox} has changes; preserved"
                )
            _git(sandbox, "checkout", "--quiet", "--detach", tip)
        out = Path(tempfile.mkdtemp(prefix=f"molt-signal-{tip[:12]}-"))
        command = [
            "uv",
            "run",
            "--no-project",
            "python",
            "tools/venv_exec.py",
            "python",
            "-B",
            "tools/perf_scoreboard.py",
            "instructions",
            "run",
            "--host",
            host,
            "--tier",
            SIGNAL_TIER,
            "--store",
            str(store),
            "--out-dir",
            str(out / "run"),
        ]
        print(f"[signal] measuring {tip[:12]} on {host}", flush=True)
        started = time.monotonic()
        result = harness_memory_guard.guarded_completed_process(
            command,
            prefix="MOLT_BENCH",
            cwd=sandbox,
            env=child_env,
            capture_output=False,
            timeout=SIGNAL_RUN_TIMEOUT_S,
        )
        print(
            f"[signal] {tip[:12]} exit {result.returncode} after "
            f"{time.monotonic() - started:.0f} s",
            flush=True,
        )
        measured.add(tip)
        if result.returncode != 0:
            # A host or instrument stop writes no record (invariant 7).
            return result.returncode


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n", 1)[0])
    sub = parser.add_subparsers(dest="action", required=True)
    worker = sub.add_parser("signal", help="measure main's tip on the signal host")
    worker.add_argument("--repo", type=Path, default=_REPO_ROOT)
    worker.add_argument("--host", default=SIGNAL_HOST)
    worker.add_argument("--store", type=Path)
    args = parser.parse_args(argv)
    return signal(args.repo, host=args.host, store=args.store)


if __name__ == "__main__":
    raise SystemExit(main())

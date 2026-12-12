#!/usr/bin/env python3
"""Drift harvest + prune: land all worktree/branch signal, then prune the rest.

The shared repo accumulates worktrees + branches faster than they land. Left
alone it becomes hundreds of stale worktrees — bad OSS hygiene and a real
signal-loss risk. This tool makes consolidation SYSTEMATIC and REPEATABLE so it
can run regularly instead of erupting into a crisis.

Policy (patch-id aware, via ``git cherry`` — a rebased/reworded commit already on
main counts as landed):

  * SUPERSEDED  — branch has 0 commits not already on origin/main → safe to prune.
  * FRESH       — a worktree with uncommitted changes OR a commit within
                  ``--fresh-hours`` (default 24h) → KEEP (active WIP; never prune).
  * SIGNAL      — branch has unique commits and is not fresh → its commits are
                  BUNDLED (durable backup) before anything is pruned, and it is
                  listed for landing (cherry-pick onto main), never silently dropped.

Zero signal loss: every unique-commit branch is written to a git bundle on the
external volume BEFORE any prune. A prune only removes a worktree/branch whose
commits are (a) already on main, or (b) captured in that bundle.

Modes:
  drift_harvest.py --report                 classify every worktree/branch (no changes)
  drift_harvest.py --bundle <path>          bundle all unique-commit branches
  drift_harvest.py --prune [--fresh-hours N]  bundle + remove non-fresh SUPERSEDED
                                            worktrees/branches (keeps SIGNAL + FRESH)
  drift_harvest.py --prune --include-signal  ALSO prune SIGNAL worktrees (commits are
                                            bundled first; use after landing them)

Never touches: the OneDrive shared checkout, the CLI-source worktree, this
worktree, or locked worktrees.
"""

from __future__ import annotations

import argparse
import os
import subprocess
import sys
import time
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass
from enum import StrEnum
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
SRC_ROOT = REPO_ROOT / "src"

_REPO_ROOT = Path(__file__).resolve().parents[1]
if str(_REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(_REPO_ROOT))

from tools.import_file import bind_repository_imports  # noqa: E402

bind_repository_imports(__file__)

from molt.custody_layout import (  # noqa: E402
    BUNDLES_DIRNAME,
    LANE_BRANCH_PREFIX,
    LIVE_WORKTREE_LIMIT,
    family_worktrees_root,
    WorktreeRegistration,
    git_directories,
    instruction_sandbox_name,
    landing_sandbox_name,
    lane_slot_index,
    parse_worktree_porcelain,
    postsubmit_sandbox_name,
)
from molt.dx import canonical_molt_root  # noqa: E402
from tools import lane_maturity  # noqa: E402
from tools.molt_dev_retire import prepare_checkout_retirement  # noqa: E402

from tools.command_execution import CommandExecutor  # noqa: E402

_COMMANDS = CommandExecutor.for_file(__file__, stem="MOLT_DEV")

# The SPRAWL threshold (`molt.custody_layout.LIVE_WORKTREE_LIMIT`).
MAX_LIVE_WORKTREES = LIVE_WORKTREE_LIMIT


# Worktrees that must never be pruned regardless of freshness.
_PROTECTED_SUBSTRINGS = ("OneDrive", "recover-mainclean-20260707", "molt-cli")


def _contains_path(parent: Path, child: Path) -> bool:
    try:
        child.resolve().relative_to(parent.resolve())
    except ValueError:
        return False
    return True


def _leave_prune_targets(targets: list[Path], root: Path) -> Path:
    current = Path.cwd().resolve()
    if not any(_contains_path(target, current) for target in targets):
        return current
    destination = root.parent.resolve()
    if any(_contains_path(target, destination) for target in targets):
        raise RuntimeError(
            "cannot prune a worktree containing the process cwd; rerun from "
            f"outside the targets, for example: Set-Location {root.parent}"
        )
    os.chdir(destination)
    return destination


def _sweep_empty_orphan_worktree_dirs(root: Path) -> list[Path]:
    registered = {row.path.resolve() for row in _worktrees(root)}
    removed: list[Path] = []
    canonical_root = canonical_molt_root(root)
    parents = (canonical_root, (canonical_root / "worktrees").resolve())
    for parent in parents:
        if not parent.is_dir():
            continue
        for candidate in parent.iterdir():
            if not candidate.is_dir() or candidate.resolve() in registered:
                continue
            if parent == canonical_root and not candidate.name.startswith("wt-"):
                continue
            try:
                candidate.rmdir()
            except OSError:
                continue
            removed.append(candidate)
    return removed


def _git(args: list[str], cwd: Path) -> subprocess.CompletedProcess:
    # Every caller names the repository: a module default once let a test that
    # rebound the global reach the real worktrees.
    return _COMMANDS.run(
        ["git", *args],
        cwd=str(cwd),
        capture_output=True,
        text=True,
        encoding="utf-8",
    )


class WorktreeState(StrEnum):
    """What the sweep may do with a registered worktree.

    Only SUPERSEDED (and SIGNAL after a verified bundle) is ever pruned; every
    other state is kept, each for its own owner.
    """

    STALE = "STALE"  # registered, directory gone: `git worktree prune` owns it
    MAIN = "MAIN"  # the main checkout
    SANDBOX = "SANDBOX"  # the landing queue's sandbox, on any volume
    SLOT = "SLOT"  # a free lane slot: a warm cache, not live work (HF-491)
    PROTECTED = "PROTECTED"  # the judging checkout or a named exception
    LOCKED = "LOCKED"  # `git worktree lock`
    MANAGED = "MANAGED"  # a managed lane: `lane retire` closes its record
    FRESH = "FRESH"  # a recent commit or uncommitted changes: live work
    SUPERSEDED = "SUPERSEDED"  # clean, idle, every commit on origin/main
    SIGNAL = "SIGNAL"  # clean, idle, unlanded commits: bundle before pruning


#: Concurrent worktree probes; each is one short Git process.
_PROBE_THREADS = 8

#: States that are not live work: the SPRAWL count skips them.
NOT_LIVE = frozenset({WorktreeState.STALE, WorktreeState.SLOT})


@dataclass(frozen=True)
class Worktree:
    """A classified worktree. A probe the decision did not need stays None:
    classification runs the cheapest probe that settles each state."""

    registration: WorktreeRegistration
    state: WorktreeState
    dirty: int | None = None  # uncommitted paths
    last: int | None = None  # last commit, epoch seconds
    uniq: int = 0  # commits not on origin/main by patch-id (SIGNAL only)

    @property
    def path(self) -> Path:
        return self.registration.path

    @property
    def branch(self) -> str | None:
        return self.registration.branch


def _worktrees(root: Path) -> list[WorktreeRegistration]:
    listing = _git(["worktree", "list", "--porcelain"], cwd=root)
    if listing.returncode != 0:
        # An empty listing would pass the SPRAWL gate; fail loud instead.
        raise RuntimeError(f"git worktree list failed: {listing.stderr.strip()}")
    return parse_worktree_porcelain(listing.stdout)


def _unique_commit_count(ref: str, root: Path) -> int:
    # git cherry marks commits not present upstream (by patch-id) with '+'.
    out = _git(["cherry", "origin/main", ref], cwd=root).stdout
    return sum(1 for ln in out.splitlines() if ln.startswith("+"))


def _last_commit_epoch(path: Path) -> int:
    r = _git(["log", "-1", "--format=%ct", "HEAD"], cwd=path)
    try:
        return int(r.stdout.strip())
    except ValueError:
        return 0


def _dirty_count(path: Path) -> int:
    # Never refresh another checkout's index: a worker's own Git command there
    # would meet our index.lock.
    r = _git(["--no-optional-locks", "status", "--porcelain"], cwd=path)
    return len([ln for ln in r.stdout.splitlines() if ln.strip()])


def _protected(path: Path, root: Path) -> bool:
    # Every cleanup Git subprocess starts in the judged repository. Keep it
    # alive even when its commits are old and already landed.
    return _contains_path(path, root) or any(
        s in str(path) for s in _PROTECTED_SUBSTRINGS
    )


def _worktree_exists(path: Path) -> bool:
    return path.is_dir()


def _slot_root(worktrees: list[WorktreeRegistration]) -> Path | None:
    # Git lists the main checkout first, independently of the invoking checkout.
    # Resolve the family once per listing, not once per row or from the caller.
    return family_worktrees_root(worktrees[0].path) if worktrees else None


def _slot_path(wt: WorktreeRegistration, slots_root: Path | None) -> bool:
    return lane_slot_index(wt.path, slots_root) is not None


def _sandbox_names(worktrees: list[WorktreeRegistration]) -> frozenset[str]:
    """The queue-owned sandbox names: the landing sandbox and its siblings,
    postsubmit's and the instruction signal's. The queue owns all three
    worktrees, on the current volume or a replaced one; storage migration
    retires a replaced one."""
    if not worktrees:
        return frozenset()
    directories = git_directories(worktrees[0].path)
    if directories is None:
        return frozenset()
    common = directories[1]
    return frozenset(
        {
            landing_sandbox_name(common),
            postsubmit_sandbox_name(common),
            instruction_sandbox_name(common),
        }
    )


def _idle_instruction_sandbox(
    wt: WorktreeRegistration, worktrees: list[WorktreeRegistration]
) -> bool:
    """The instruction sandbox between runs: detached, like a free slot."""
    directories = git_directories(worktrees[0].path) if worktrees else None
    return (
        directories is not None
        and wt.branch is None
        and wt.path.name == instruction_sandbox_name(directories[1])
    )


def live_worktree_count(root: Path) -> int:
    """Count what the SPRAWL gate counts: registered worktrees still on disk,
    except free lane slots (detached at a slot path) and the idle instruction
    sandbox (detached between signal runs).

    This reads one ``git worktree list``; it skips the per-worktree status and
    patch-id probes that ``classify`` needs, so a session-start digest can
    afford it.
    """
    worktrees = _worktrees(root)
    slots_root = _slot_root(worktrees)
    return sum(
        1
        for wt in worktrees
        if _worktree_exists(wt.path)
        and not (wt.branch is None and _slot_path(wt, slots_root))
        and not _idle_instruction_sandbox(wt, worktrees)
    )


def _classify_one(
    wt: WorktreeRegistration,
    *,
    main: bool,
    sandboxes: frozenset[str],
    slots_root: Path | None,
    root: Path,
    cutoff: float,
) -> Worktree:
    """Settle one state with the cheapest probes first (Invariant: a state
    that needs no Git probe runs none). Order: stat, then the listing's own
    facts, then `git log -1` (cheap), then `git status` (walks the tree), then
    `git cherry` (patch ids) only for the SUPERSEDED-or-SIGNAL decision."""
    if not _worktree_exists(wt.path):
        return Worktree(wt, WorktreeState.STALE)
    if main:
        return Worktree(wt, WorktreeState.MAIN)
    if wt.path.name in sandboxes:
        return Worktree(wt, WorktreeState.SANDBOX)
    if wt.branch is None and _slot_path(wt, slots_root):
        dirty = _dirty_count(wt.path)
        if dirty == 0:
            return Worktree(wt, WorktreeState.SLOT, dirty=0)
    else:
        dirty = None
    if _protected(wt.path, root):
        return Worktree(wt, WorktreeState.PROTECTED, dirty=dirty)
    if wt.locked:
        return Worktree(wt, WorktreeState.LOCKED, dirty=dirty)
    if (wt.branch or "").startswith(LANE_BRANCH_PREFIX):
        return Worktree(wt, WorktreeState.MANAGED, dirty=dirty)
    last = _last_commit_epoch(wt.path)
    if last >= cutoff:
        return Worktree(wt, WorktreeState.FRESH, dirty=dirty, last=last)
    if dirty is None:
        dirty = _dirty_count(wt.path)
    if dirty > 0:
        return Worktree(wt, WorktreeState.FRESH, dirty=dirty, last=last)
    ref = wt.branch or wt.head or ""
    uniq = _unique_commit_count(ref, root) if ref else 0
    state = WorktreeState.SUPERSEDED if uniq == 0 else WorktreeState.SIGNAL
    return Worktree(wt, state, dirty=0, last=last, uniq=uniq)


def classify(fresh_hours: float, now: float, *, root: Path) -> list[Worktree]:
    worktrees = _worktrees(root)
    slots_root = _slot_root(worktrees)
    sandboxes = _sandbox_names(worktrees)
    cutoff = now - fresh_hours * 3600

    def one(indexed: tuple[int, WorktreeRegistration]) -> Worktree:
        index, wt = indexed
        return _classify_one(
            wt,
            main=index == 0,  # Git lists the main checkout first
            sandboxes=sandboxes,
            slots_root=slots_root,
            root=root,
            cutoff=cutoff,
        )

    # Each worktree's probes read only that worktree, so they run concurrently
    # (measured: seven `git status` probes 526 ms serial, 220 ms on 8 threads);
    # results keep the listing's order.
    with ThreadPoolExecutor(
        max_workers=max(1, min(_PROBE_THREADS, len(worktrees))),
        thread_name_prefix="drift-classify",
    ) as executor:
        return list(executor.map(one, enumerate(worktrees)))


def gate(
    rows: list[Worktree], now: float, *, max_worktrees: int, max_signal_age_hours: float
) -> list[str]:
    """Return a list of drift violations (empty == clean).

    Two failure classes, matching the 100-worktree / 165-branch incident this
    tool exists to prevent:

      * SPRAWL   — more than ``max_worktrees`` live worktrees. Long-lived
                   worktrees are the drift substrate; agents must work in
                   short-lived worktrees off the canonical checkout and prune
                   after landing.
      * STALE-SIGNAL — a SIGNAL worktree (unique unlanded commits) whose tip is
                   older than ``max_signal_age_hours``. Unlanded signal that
                   ages is drift: harvest it (cherry-pick/reconcile onto
                   origin/main) and prune, or it rots into a 130-worktree mess.

    Fresh SIGNAL (recent WIP) never trips the gate — only aged, unlanded work.
    """
    violations: list[str] = []
    live = [r for r in rows if r.state not in NOT_LIVE]
    if len(live) > max_worktrees:
        violations.append(
            f"SPRAWL: {len(live)} live worktrees > max {max_worktrees}. "
            f"Prune landed/superseded worktrees: drift_harvest.py --prune"
        )
    cutoff = now - max_signal_age_hours * 3600
    for r in rows:
        if r.state is WorktreeState.SIGNAL and r.last and r.last < cutoff:
            age_h = (now - r.last) / 3600
            violations.append(
                f"STALE-SIGNAL ({age_h:.0f}h, uniq={r.uniq}): "
                f"{r.branch or '(detached)'} {r.path} — harvest onto "
                f"origin/main + prune, or record an evidence-backed blocker"
            )
    return violations


def bundle_signal(rows: list[Worktree], bundle_path: Path, *, root: Path) -> set[Path]:
    """Bundle every unique-commit worktree and return the set of worktree PATHS
    whose commits are now durably captured.

    A detached-HEAD worktree (no branch, but ``uniq > 0``) is captured by its
    per-worktree ``worktrees/<id>/HEAD`` ref, so it can never be pruned without
    a backup and the bundle writes no hidden ref (its HEAD already protects it
    from GC while the worktree lives). The returned set is the prune-safety
    predicate: a SIGNAL worktree is prunable only if it is in this set. This must
    stay in lockstep with the prune gate; keying bundle-safety on ``branch`` while
    keying prune-safety on ``state`` alone loses detached-HEAD commits (the exact
    zero-signal-loss violation this guards).
    """
    captured: set[Path] = set()
    refs: list[str] = []
    for r in rows:
        if r.uniq <= 0:
            continue
        head = r.registration.head or ""
        if r.branch:
            refs.append(r.branch)
            captured.add(r.path)
        elif head:
            git_dir = _git(["rev-parse", "--absolute-git-dir"], cwd=r.path)
            if git_dir.returncode == 0:
                refs.append(f"worktrees/{Path(git_dir.stdout.strip()).name}/HEAD")
                captured.add(r.path)
    if not refs:
        return captured
    bundle_path.parent.mkdir(parents=True, exist_ok=True)
    res = _git(["bundle", "create", str(bundle_path), *sorted(set(refs))], cwd=root)
    if res.returncode != 0:
        raise SystemExit(f"bundle failed: {res.stderr}")
    return captured


def prune(
    root: Path,
    rows: list[Worktree],
    *,
    captured: frozenset[Path] | set[Path] = frozenset(),
    include_signal: bool = False,
) -> tuple[int, int]:
    """Retire every SUPERSEDED worktree, and with ``include_signal`` every SIGNAL
    one whose commits ``captured`` holds; return (worktrees, branches) retired.

    A slot keeps its path, detached at origin/main, so the next lane inherits
    its Cargo target and environment warm (HF-491); any other worktree goes.
    """

    def prunable(row: Worktree) -> bool:
        if row.state is WorktreeState.SUPERSEDED:
            return True  # commits already on origin/main
        # NEVER prune SIGNAL unless its commits were durably captured this run
        # (branch OR detached-HEAD synthetic ref). Prune-safety == bundle-safety.
        return (
            include_signal
            and row.state is WorktreeState.SIGNAL
            and row.path in captured
        )

    targets = [row for row in rows if prunable(row)]
    cleanup_cwd = _leave_prune_targets([row.path for row in targets], root)
    print(f"cleanup cwd: {cleanup_cwd}")
    slots_root = _slot_root(_worktrees(root))
    removed = 0
    deleted = 0
    for r in targets:
        path = r.path
        if _slot_path(r.registration, slots_root):
            released = (
                _git(["switch", "--quiet", "--detach", "origin/main"], cwd=path)
            ).returncode == 0
        else:
            with prepare_checkout_retirement(path) as finish_retirement:
                released = (
                    _git(["worktree", "remove", str(path)], cwd=root).returncode == 0
                )
                if released:
                    finish_retirement()
        if not released:
            continue
        removed += 1
        lane_maturity.complete_worktree_lanes_fail_open(repo_root=root, worktree=path)
        if r.branch:
            # Force-delete the branch ONLY if we can PROVE its work is safe: the
            # tip is an ancestor of origin/main (truly landed — immune to a
            # git-cherry merge-commit miscount), OR its commits were captured in
            # this run's bundle. Otherwise fall back to `-d` (refuses unmerged).
            on_main = (
                _git(
                    ["merge-base", "--is-ancestor", r.branch, "origin/main"],
                    cwd=root,
                ).returncode
                == 0
            )
            flag = "-D" if (on_main or path in captured) else "-d"
            if _git(["branch", flag, r.branch], cwd=root).returncode == 0:
                deleted += 1
    _git(["worktree", "prune"], cwd=root)
    swept = _sweep_empty_orphan_worktree_dirs(root)
    # Delete any remaining fully-merged branches (not checked out anywhere).
    merged = _git(
        ["branch", "--merged", "origin/main", "--format=%(refname:short)"], cwd=root
    ).stdout
    for b in merged.splitlines():
        b = b.strip()
        if b and b != "main" and not b.startswith(LANE_BRANCH_PREFIX):
            if _git(["branch", "-d", b], cwd=root).returncode == 0:
                deleted += 1
    print(f"swept empty orphan worktree dirs={len(swept)}")
    return removed, deleted


def main() -> int:
    # Gate verdicts must reach a cp1252 Windows console intact rather than
    # crash the pre-push hook mid-report.
    for stream in (sys.stdout, sys.stderr):
        reconfigure = getattr(stream, "reconfigure", None)
        if reconfigure is not None:
            reconfigure(errors="backslashreplace")
    ap = argparse.ArgumentParser()
    ap.add_argument(
        "--repo",
        default=str(REPO_ROOT),
        help="the repository whose worktrees to judge (default: this checkout)",
    )
    ap.add_argument("--report", action="store_true")
    ap.add_argument("--prune", action="store_true")
    ap.add_argument("--include-signal", action="store_true")
    ap.add_argument("--fresh-hours", type=float, default=24.0)
    ap.add_argument("--bundle", default=None, help="bundle output path")
    ap.add_argument("--now", type=float, default=None, help="override epoch (tests)")
    ap.add_argument(
        "--gate",
        action="store_true",
        help="fail (exit 1) on drift: worktree sprawl or aged unlanded SIGNAL",
    )
    ap.add_argument("--max-worktrees", type=int, default=MAX_LIVE_WORKTREES)
    ap.add_argument("--max-signal-age-hours", type=float, default=72.0)
    ap.add_argument(
        "--no-fetch",
        action="store_true",
        help="skip 'git fetch origin' (for pre-push hooks: the push already "
        "contacts origin, and a stale origin/main only risks a benign false "
        "positive — never a missed prune)",
    )
    args = ap.parse_args()
    root = Path(args.repo).resolve()

    if not args.no_fetch:
        _git(["fetch", "origin", "--quiet"], cwd=root)
    now = args.now if args.now is not None else time.time()
    rows = classify(args.fresh_hours, now, root=root)

    counts = Counter(r.state.value for r in rows)
    print("drift classification:", dict(sorted(counts.items())))
    for r in sorted(rows, key=lambda x: x.state.value):
        if r.state in (WorktreeState.SIGNAL, WorktreeState.SUPERSEDED):
            print(
                f"  {r.state.value:11s} uniq={r.uniq} dirty={r.dirty} "
                f"{r.branch or '(detached)'}  {r.path}"
            )

    if args.gate:
        violations = gate(
            rows,
            now,
            max_worktrees=args.max_worktrees,
            max_signal_age_hours=args.max_signal_age_hours,
        )
        if violations:
            print(f"\nDRIFT GATE FAILED ({len(violations)} violation(s)):")
            for v in violations:
                print(f"  ✗ {v}")
            return 1
        print("\nDRIFT GATE PASSED (no sprawl, no aged unlanded signal)")
        return 0

    captured: set[Path] = set()
    if args.bundle or args.prune:
        # Signal custody follows the checkout family, never scratch/build env.
        # An explicit --bundle is an operator-chosen export destination.
        default_root = canonical_molt_root(root)
        bundle_path = Path(
            args.bundle
            or (default_root / BUNDLES_DIRNAME / f"drift-harvest-{int(now)}.bundle")
        )
        captured = bundle_signal(rows, bundle_path, root=root)
        print(f"bundled {len(captured)} signal worktrees -> {bundle_path}")

    if not args.prune:
        return 0

    removed, deleted = prune(
        root, rows, captured=captured, include_signal=args.include_signal
    )
    print(f"pruned worktrees={removed} branches={deleted}")
    print(f"remaining worktrees: {len(_worktrees(root))}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

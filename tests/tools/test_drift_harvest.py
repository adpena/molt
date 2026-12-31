"""Unit tests for tools/drift_harvest.py classification.

Pin the safety invariants: protected/locked/fresh worktrees are NEVER classified
prunable; a gone directory is STALE; only clean+old worktrees with no unique
commits are SUPERSEDED (prunable); clean+old WITH unique commits is SIGNAL
(bundled, never silently dropped).
"""

from __future__ import annotations

from collections.abc import Callable
from contextlib import nullcontext
from pathlib import Path
from typing import Literal

import pytest

import tools.drift_harvest as dh
from molt.custody_layout import WorktreeRegistration
from tools.drift_harvest import Worktree, WorktreeState as S

Probe = Literal["log", "status", "cherry"]


def _reg(
    path: str | Path,
    branch: str | None = None,
    *,
    head: str | None = None,
    locked: bool = False,
) -> WorktreeRegistration:
    return WorktreeRegistration(
        path=Path(path),
        head=head,
        branch=branch,
        detached=branch is None,
        locked=locked,
    )


def test_classify_assigns_states(monkeypatch: pytest.MonkeyPatch) -> None:
    now = 1_000_000.0
    wts = [
        # Git lists the main checkout first.
        _reg("/d/Molt/molt-src", "main"),
        _reg("/Users/x/OneDrive/Documents/molt", "main"),
        _reg("/d/Molt/worktrees/recover-mainclean-20260707", "x"),
        _reg("/d/Molt/worktrees/molt-cli", "cli"),
        _reg("/d/wt/locked", "l", locked=True),
        _reg("/d/wt/fresh-dirty", "fd"),
        _reg("/d/wt/fresh-recent", "fr"),
        _reg("/d/wt/superseded", "sup"),
        _reg("/d/wt/signal", "sig"),
        _reg("/d/wt/gone", "g"),
    ]
    monkeypatch.setattr(dh, "_worktrees", lambda _root: wts)
    monkeypatch.setattr(dh, "_worktree_exists", lambda p: p.name != "gone")
    monkeypatch.setattr(
        dh,
        "_dirty_paths",
        lambda p: (Path(__file__),) if p.name == "fresh-dirty" else (),
    )
    monkeypatch.setattr(
        dh,
        "_last_commit_epoch",
        lambda p: (now - 60) if p.name == "fresh-recent" else 0,
    )
    uniq = {
        "fd": 1,
        "fr": 1,
        "sup": 0,
        "sig": 5,
        "l": 2,
        "x": 0,
        "cli": 0,
        "main": 0,
        "g": 0,
    }
    monkeypatch.setattr(dh, "_unique_commit_count", lambda ref, _root: uniq.get(ref, 0))

    state = {
        str(r.path): r.state
        for r in dh.classify(fresh_hours=24.0, now=now, root=Path("/d/repo"))
    }
    assert state == {
        "/d/Molt/molt-src": S.MAIN,
        "/Users/x/OneDrive/Documents/molt": S.PROTECTED,
        "/d/Molt/worktrees/recover-mainclean-20260707": S.PROTECTED,
        "/d/Molt/worktrees/molt-cli": S.PROTECTED,
        "/d/wt/locked": S.LOCKED,
        "/d/wt/fresh-dirty": S.FRESH,
        "/d/wt/fresh-recent": S.FRESH,
        "/d/wt/superseded": S.SUPERSEDED,
        "/d/wt/signal": S.SIGNAL,
        "/d/wt/gone": S.STALE,
    }


def test_classify_runs_only_the_probes_a_state_needs(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Classification is lazy: a state the listing settles runs no Git probe;
    a recent commit settles FRESH without walking the tree (`git status`);
    only an idle worktree pays for patch ids (`git cherry`)."""
    now = 1_000_000.0
    wts = [
        _reg("/d/Molt/molt-src", "main"),
        _reg("/Users/x/OneDrive/Documents/molt", "prot"),
        _reg("/d/wt/locked", "lk", locked=True),
        _reg("/d/wt/managed", "lane/x"),
        _reg("/d/wt/fresh-recent", "fr"),
        _reg("/d/wt/fresh-dirty", "fd"),
        _reg("/d/wt/old-clean", "oc"),
    ]
    probes: list[tuple[Probe, str]] = []

    def probe[T](kind: Probe, result: Callable[[Path], T]) -> Callable[[Path], T]:
        def run(path: Path) -> T:
            probes.append((kind, path.name))
            return result(path)

        return run

    monkeypatch.setattr(dh, "_worktrees", lambda _root: wts)
    monkeypatch.setattr(dh, "_worktree_exists", lambda _p: True)
    monkeypatch.setattr(
        dh,
        "_dirty_paths",
        probe("status", lambda p: (Path(__file__),) if p.name == "fresh-dirty" else ()),
    )
    monkeypatch.setattr(
        dh,
        "_last_commit_epoch",
        probe(
            "log",
            lambda p: int(now - 60) if p.name in {"fresh-recent", "managed"} else 0,
        ),
    )

    def cherry(ref: str, _root: Path) -> int:
        probes.append(("cherry", ref))
        return 3

    monkeypatch.setattr(dh, "_unique_commit_count", cherry)
    rows = dh.classify(fresh_hours=24.0, now=now, root=Path("/d/repo"))
    # Worktrees are probed concurrently; each one's probes stay in cost order,
    # and the rows keep the listing's order.
    assert [row.path for row in rows] == [wt.path for wt in wts]
    by_worktree: dict[str, list[str]] = {}
    for kind, name in probes:
        by_worktree.setdefault("old-clean" if name == "oc" else name, []).append(kind)
    assert by_worktree == {
        "managed": ["log"],
        "fresh-recent": ["log"],
        "fresh-dirty": ["log", "status"],
        "old-clean": ["log", "status", "cherry"],
    }


def test_classify_protects_executing_repository_without_name_conventions(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    repository = tmp_path / "ordinary-checkout"
    sibling = tmp_path / "ordinary-retired-checkout"
    repository.mkdir()
    sibling.mkdir()
    monkeypatch.setattr(
        dh,
        "_worktrees",
        # Git lists the main checkout first.
        lambda _root: [
            _reg(path, head="c" * 40)
            for path in (tmp_path / "main", repository, sibling)
        ],
    )
    monkeypatch.setattr(dh, "_dirty_paths", lambda _path: ())
    monkeypatch.setattr(dh, "_last_commit_epoch", lambda _path: 0)
    monkeypatch.setattr(dh, "_unique_commit_count", lambda _ref, _root: 0)

    states = {
        row.path: row.state for row in dh.classify(24.0, 1_000_000.0, root=repository)
    }

    assert states[repository] is S.PROTECTED
    assert states[sibling] is S.SUPERSEDED
    assert dh._protected(repository / ".." / repository.name, repository)
    assert dh._protected(repository.parent, repository)


def test_prune_leaves_target_cwd_before_removal(monkeypatch, tmp_path):
    repo_root = tmp_path / "molt"
    worktree = repo_root / "wt-old"
    worktree.mkdir(parents=True)
    monkeypatch.chdir(worktree)

    destination = dh._leave_prune_targets([worktree], repo_root)

    assert destination == tmp_path.resolve()
    assert Path.cwd() == tmp_path.resolve()


def test_empty_orphan_sweep_is_bounded_and_preserves_nonempty(monkeypatch, tmp_path):
    repo_root = tmp_path / "molt"
    repo_root.mkdir()
    empty = tmp_path / "wt-empty"
    nonempty = tmp_path / "wt-nonempty"
    unrelated = tmp_path / "empty-unrelated"
    empty.mkdir()
    nonempty.mkdir()
    unrelated.mkdir()
    (nonempty / "signal.txt").write_text("keep", encoding="utf-8")
    monkeypatch.setattr(dh, "canonical_molt_root", lambda _root: tmp_path)
    monkeypatch.setattr(dh, "_worktrees", lambda _root: [])

    removed = dh._sweep_empty_orphan_worktree_dirs(repo_root)

    assert removed == [empty]
    assert not empty.exists()
    assert nonempty.exists()
    assert unrelated.exists()


def test_gate_fails_on_sprawl_and_aged_signal_but_not_fresh():
    # The enforcement gate makes drift BLOCKING: worktree sprawl and aged
    # unlanded SIGNAL both fail; fresh SIGNAL and STALE registrations do not.
    now = 1_000_000.0
    hour = 3600.0
    # Clean: 2 live worktrees, one FRESH-recent SIGNAL (2h old) — under thresholds.
    clean = [
        Worktree(_reg("/a", "a"), S.FRESH, last=int(now - hour)),
        Worktree(_reg("/sig", "s"), S.SIGNAL, uniq=3, last=int(now - 2 * hour)),
    ]
    assert dh.gate(clean, now, max_worktrees=24, max_signal_age_hours=72.0) == []

    # Sprawl: 3 live worktrees over a max of 2 → one SPRAWL violation.
    sprawl = [
        Worktree(_reg(f"/w{i}", f"b{i}"), S.FRESH, last=int(now)) for i in range(3)
    ]
    v = dh.gate(sprawl, now, max_worktrees=2, max_signal_age_hours=72.0)
    assert len(v) == 1 and v[0].startswith("SPRAWL")

    # Aged SIGNAL (100h old) trips STALE-SIGNAL; a STALE registration never counts
    # as a live worktree and never trips the signal check.
    aged = [
        Worktree(_reg("/old", "old"), S.SIGNAL, uniq=5, last=int(now - 100 * hour)),
        Worktree(_reg("/gone", "g"), S.STALE),
    ]
    v2 = dh.gate(aged, now, max_worktrees=24, max_signal_age_hours=72.0)
    assert len(v2) == 1 and v2[0].startswith("STALE-SIGNAL")


def test_no_fetch_flag_skips_origin_refresh(monkeypatch, capsys):
    calls = []

    class _R:
        returncode = 0
        stdout = ""
        stderr = ""

    def fake_git(args, cwd=None):
        calls.append(list(args))
        return _R()

    monkeypatch.setattr(dh, "_git", fake_git)
    monkeypatch.setattr(dh, "_worktrees", lambda _root: [])
    monkeypatch.setattr(
        "sys.argv", ["drift_harvest.py", "--gate", "--no-fetch", "--now", "1"]
    )

    assert dh.main() == 0
    assert ["fetch", "origin", "--quiet"] not in calls
    assert "DRIFT GATE PASSED" in capsys.readouterr().out


@pytest.mark.parametrize("entry", ["main", "free-slot", "busy-slot"])
def test_free_lane_slots_are_neither_live_nor_prunable(monkeypatch, tmp_path, entry):
    """A released lane slot is detached at a slot path: a warm cache, not work
    in progress (HF-491). The SPRAWL count and --prune skip it; a slot that
    holds a lane, or one with changes, stays an ordinary worktree."""
    main = tmp_path / "molt-src"
    slots = tmp_path / "worktrees"
    for path in (main, slots / "slot-01", slots / "slot-02", slots / "slot-03"):
        path.mkdir(parents=True)
    wts = [
        _reg(main, "main"),
        _reg(slots / "slot-01", head="a" * 40),
        _reg(slots / "slot-02", "lane/busy"),
        _reg(slots / "slot-03", head="b" * 40),
        _reg(slots / "pool" / "slot-04", head="c" * 40),
    ]
    monkeypatch.setattr(dh, "_worktrees", lambda _root: wts)
    monkeypatch.setattr(dh, "_worktree_exists", lambda _path: True)
    monkeypatch.setattr(
        dh,
        "_dirty_paths",
        lambda path: (Path(__file__),) if path.name == "slot-03" else (),
    )
    monkeypatch.setattr(dh, "_last_commit_epoch", lambda _path: 0)
    monkeypatch.setattr(dh, "_unique_commit_count", lambda _ref, _root: 0)

    root = {
        "main": main,
        "free-slot": slots / "slot-01",
        "busy-slot": slots / "slot-02",
    }[entry]
    assert dh.live_worktree_count(root) == 3
    states = {
        row.path.name: row.state
        for row in dh.classify(fresh_hours=24.0, now=1_000_000.0, root=root)
    }
    assert states["slot-01"] is S.SLOT
    # A managed lane is `lane retire`'s, which also closes its record.
    assert states["slot-02"] is (S.PROTECTED if entry == "busy-slot" else S.IDLE)
    assert states["molt-src"] is S.MAIN
    assert states["slot-03"] is S.FRESH
    assert states["slot-04"] is S.SLOT
    rows = dh.classify(fresh_hours=24.0, now=1_000_000.0, root=root)
    violations = dh.gate(rows, 1_000_000.0, max_worktrees=3, max_signal_age_hours=1.0)
    if entry == "busy-slot":
        assert not violations
    else:
        assert len(violations) == 1 and "lane/busy" in violations[0]


def test_classify_keeps_the_queue_sandbox_on_every_volume(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    """The landing queue owns its sandbox; a copy left on a replaced volume
    is storage migration's. Neither is ever drift's to prune."""
    from molt.custody_layout import (
        instruction_sandbox_name,
        landing_sandbox_name,
        postsubmit_sandbox_name,
    )

    main = tmp_path / "molt-src"
    (main / ".git").mkdir(parents=True)
    (main / ".git" / "HEAD").write_text("ref: refs/heads/main\n", encoding="utf-8")
    name = landing_sandbox_name((main / ".git").resolve())
    current = tmp_path / "artifact" / "worktrees" / name
    replaced = tmp_path / "old-volume" / "worktrees" / name
    # Postsubmit's and the instruction signal's sandboxes are its siblings.
    signal = current.with_name(instruction_sandbox_name((main / ".git").resolve()))
    postsubmit = current.with_name(postsubmit_sandbox_name((main / ".git").resolve()))
    other = tmp_path / "worktrees" / "wt-old"
    wts = [_reg(main, "main")] + [
        _reg(path, head="c" * 40)
        for path in (current, replaced, signal, postsubmit, other)
    ]
    monkeypatch.setattr(dh, "_worktrees", lambda _root: wts)
    monkeypatch.setattr(dh, "_worktree_exists", lambda _path: True)
    monkeypatch.setattr(dh, "_dirty_paths", lambda _path: ())
    monkeypatch.setattr(dh, "_last_commit_epoch", lambda _path: 0)
    monkeypatch.setattr(dh, "_unique_commit_count", lambda _ref, _root: 0)

    states = {row.path: row.state for row in dh.classify(24.0, 1_000_000.0, root=main)}
    assert states == {
        main: S.MAIN,
        current: S.SANDBOX,
        replaced: S.SANDBOX,
        signal: S.SANDBOX,
        postsubmit: S.SANDBOX,
        other: S.SUPERSEDED,
    }
    assert dh.live_worktree_count(main) == 2
    rows = dh.classify(24.0, 1_000_000.0, root=main)
    assert not dh.gate(rows, 1_000_000.0, max_worktrees=2, max_signal_age_hours=1.0)


def _harvest_repository(tmp_path: Path) -> Path:
    main = tmp_path / "molt-src"
    main.mkdir()
    for args in (
        ["init", "-b", "main"],
        [
            "-c",
            "user.name=fixture",
            "-c",
            "user.email=test@example.org",
            "commit",
            "--allow-empty",
            "-m",
            "base",
        ],
        ["update-ref", "refs/remotes/origin/main", "HEAD"],
    ):
        dh._git(args, main).check_returncode()
    return main


def test_prune_releases_a_landed_slot_and_removes_other_worktrees(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    """A slot keeps its path, detached at origin/main, so its Cargo target and
    environment stay warm (HF-491); any other superseded worktree goes."""
    main = _harvest_repository(tmp_path)
    slot, stray = (tmp_path / "worktrees" / name for name in ("slot-04", "wt-stray"))
    for path, branch in ((slot, "design/x"), (stray, "perf/y")):
        dh._git(["worktree", "add", "-b", branch, str(path)], main).check_returncode()
    scratch = tmp_path / "scratch"
    scratch.mkdir()
    live_payload = scratch / "postsubmit"
    live_payload.write_bytes(b"current proof input")
    monkeypatch.setattr("molt.dx.scratch_root", lambda _path, *_: scratch)
    monkeypatch.setattr(
        dh.lane_maturity, "complete_worktree_lanes_fail_open", lambda **_kw: None
    )

    monkeypatch.setattr(
        dh, "prepare_checkout_retirement", lambda _path: nullcontext(lambda: None)
    )
    rows = [
        Worktree(w, S.SUPERSEDED, dirty=0)
        for w in dh._worktrees(main)
        if w.path != main
    ]
    from tools.molt_dev import landing_checkout_lease

    # A live landing in either checkout keeps it.
    with landing_checkout_lease(slot), landing_checkout_lease(stray):
        assert dh.prune(main, rows) == (0, 0)
        assert {row.path for row in rows} <= {w.path for w in dh._worktrees(main)}
    assert dh.prune(main, rows) == (2, 2)
    remaining = [w for w in dh._worktrees(main) if w.path != main]
    assert len(remaining) == 1 and remaining[0].path == slot and remaining[0].detached
    assert not stray.exists()
    assert live_payload.read_bytes() == b"current proof input"


def test_landed_lane_with_idle_edits_requires_recall(tmp_path: Path) -> None:
    """A four-day-old edit is neither active work nor safe to prune."""
    main = _harvest_repository(tmp_path)
    lane = tmp_path / "checkout"
    dh._git(
        ["worktree", "add", "-b", "lane/landed", str(lane)], main
    ).check_returncode()
    edits = lane / "new files"
    edits.mkdir()
    changed = edits / "draft"
    changed.write_text("uncommitted", encoding="utf-8")
    last = int(changed.stat().st_mtime)
    now = last + 96 * 3600
    rows = dh.classify(24, now, root=main)
    row = next(r for r in rows if r.branch == "lane/landed")
    assert (row.state, row.last, row.dirty, row.uniq) == (S.IDLE, last, 1, 0)
    issues = dh.gate(rows, now, max_worktrees=2, max_signal_age_hours=72)
    assert len(issues) == 1
    for fact in ("IDLE", "96", "lane/landed", str(lane), "dirty=1", "uniq=0"):
        assert fact in issues[0]

    # A holder can disappear between the inventory and retirement.
    stale = Worktree(_reg(tmp_path / "gone"), S.STALE)
    old = Worktree(row.registration, S.SUPERSEDED)
    dh._git(["config", "gc.worktreePruneExpire", "now"], main).check_returncode()
    # Temporary-directory cleanup can remove only the Git pointer. Neither
    # admission nor the postsubmit sweep may mistake the surviving draft for
    # a free slot, or run git status in a parent checkout.
    (lane / ".git").unlink()
    rows = dh.classify(24, now, root=main)
    row = next(r for r in rows if r.branch == "lane/landed")
    assert row.state is S.BROKEN and row.dirty is None
    assert dh.live_worktree_count(main) == 2
    issues = dh.gate(rows, now, max_worktrees=2, max_signal_age_hours=72)
    assert len(issues) == 1 and "BROKEN" in issues[0] and str(lane) in issues[0]
    assert dh.prune(main, [old, stale]) == (0, 0)
    assert row.registration in dh._worktrees(main)
    assert changed.read_text(encoding="utf-8") == "uncommitted"
    assert dh._git(["rev-parse", "lane/landed"], main).returncode == 0
    lane.rename(tmp_path / "survivor")
    assert dh.prune(main, [old, stale]) == (0, 0)
    assert row.registration in dh._worktrees(main)
    assert dh.live_worktree_count(main) == 2

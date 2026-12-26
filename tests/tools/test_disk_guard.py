"""Teeth for the deterministic, agent-safe disk guard (tools/disk_guard.py).

Proves (M05 -- a gate that cannot fail certifies nothing):

  * ``ensure_free`` reclaims stale dirs in a temp fixture and STOPS once the
    target free-space is met (no over-deletion);
  * an ACTIVE dir -- recently touched OR holding a Cargo build lock -- is NEVER
    reclaimed, by ``ensure_free`` and by the pure planner;
  * the AGENT-SAFETY source scan finds ZERO process-actuation tokens in the
    module's executable code (no kill / Popen / signal / taskkill / subprocess);
  * reclamation is IDEMPOTENT (a second call above threshold is a no-op),
    and measurement failures remain visible to callers;
  * the GC retires a pinned session's target once idle past its limit, and
    checkout state by last use and owner, never under a held lock;
  * the self-test canaries are all LIVE (gate-liveness).
"""

from __future__ import annotations

import io
import json
import errno
import os
import sys
import time
import tokenize
from collections.abc import Callable, Iterator, Mapping, Sequence
from contextlib import contextmanager
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[2]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

import tools.disk_guard as dg  # noqa: E402
from molt import checkout_state, dx  # noqa: E402

_GB = 1024**3


def _guard_marker(markers: Path, pid: int, status: str, **fields) -> Path:
    token = f"{pid:032x}"
    marker = markers / f"guard-{pid}-{token}.json"
    marker.write_text(
        json.dumps(
            {
                "schema_version": 2,
                "pid": pid,
                "token": token,
                "status": status,
                "guard_process": {"pid": pid, "started_at_ns": pid * 100},
                # Existing filesystem fixtures represent an unpublished
                # launch, not a claim that these invented pids are alive.
                "child_launch_state": "recorded"
                if status == "completed"
                else "pending",
                "child_process": (
                    {"pid": pid + 1000, "started_at_ns": pid * 100 + 1}
                    if status == "completed"
                    else None
                ),
                **fields,
            }
        ),
        encoding="utf-8",
    )
    return marker


# --- helpers ----------------------------------------------------------------


def _make_dir(path: Path, *, size_bytes: int, age_s: float, now: float) -> int:
    """Create a dir with a file of ~size_bytes and set its mtime to now-age_s."""
    path.mkdir(parents=True, exist_ok=True)
    blob = path / "artifact.bin"
    # Small on-disk footprint; the SIMULATED free-space fn uses the declared
    # size, so we do not actually write gigabytes.
    blob.write_bytes(b"\0" * min(size_bytes, 4096))
    stamp = now - age_s
    os.utime(path, (stamp, stamp))
    os.utime(blob, (stamp, stamp))
    return size_bytes


def _make_cargo_target(path: Path, *, size_bytes: int, age_s: float, now: float) -> int:
    """`_make_dir`, marked as Cargo marks every target it creates (HF-1047)."""
    path.mkdir(parents=True, exist_ok=True)
    marker = path / "CACHEDIR.TAG"
    marker.write_bytes(b"\0")
    os.utime(marker, (now - age_s, now - age_s))
    return _make_dir(path, size_bytes=size_bytes, age_s=age_s, now=now)


def _historical_retirement(root, owning_root, *, reason, owner, kind, now=None):
    """An independent persisted-v2 fixture; no current producer may write it."""
    import hashlib
    from datetime import UTC, datetime
    from types import SimpleNamespace

    moment = 1_700_000_000.0 if now is None else now
    name = (
        hashlib.sha256(os.fsencode(root)).hexdigest()
        + f"-{int(moment * 1_000_000_000)}"
    )
    target = (
        owning_root
        / "retired"
        / datetime.fromtimestamp(moment, UTC).strftime("%Y-%m-%d")
        / name
    )
    target.parent.mkdir(parents=True, exist_ok=True)
    root.rename(target)
    record = target.with_name(target.name + ".retirement.json")
    record.write_text(
        json.dumps(
            {
                "schema": "molt.soft-retirement.v2",
                "original_path": str(root),
                "reason": reason,
                "retired_at": moment,
                "owner": owner,
                "kind": kind,
            }
        ),
        encoding="utf-8",
    )
    return SimpleNamespace(
        path=target,
        record_path=record,
        original=root,
        reason=reason,
        retired_at=moment,
        owner=owner,
        kind=kind,
    )


class _SimulatedVolume:
    """A controlled capacity feed, publishing changes after each retirement.

    Each vanished source triggers the declared free-space observation. This
    tests that the caller rereads capacity and stops when it rises (for example
    when an independent collector frees old retirements). It does not model a
    rename releasing blocks; the separate real-retirement accounting test
    proves that a same-volume move alone leaves capacity unchanged.
    """

    def __init__(self, start_free: int, sized: dict[Path, int]) -> None:
        self.start_free = start_free
        self.sized = sized

    def __call__(self) -> int:
        reclaimed = sum(sz for p, sz in self.sized.items() if not p.exists())
        return self.start_free + reclaimed


def _cfg(**over) -> dg.GuardConfig:
    base = dict(
        high_water_bytes=25 * _GB,
        target_bytes=40 * _GB,
        min_idle_s=15 * 60.0,
    )
    base.update(over)
    return dg.GuardConfig(**base)


def _registered_worktree_scope(
    tmp_path: Path, *, separate_git_dir: Path | None = None
) -> tuple[Path, Path, Path]:
    """Produce registrations through the actual Git worktree boundary."""
    from tests.test_dx_run_context import _git

    scope = tmp_path
    main = scope / "molt-src"
    linked = scope / "worktrees" / "lane"
    main.mkdir(parents=True)
    options = (
        [] if separate_git_dir is None else [f"--separate-git-dir={separate_git_dir}"]
    )
    _git(main, "init", "-q", "-b", "main", *options)
    (main / "tracked").write_text("source\n", encoding="utf-8")
    _git(main, "add", "tracked")
    _git(main, "commit", "-q", "-m", "source")
    _git(main, "worktree", "add", "-q", "--detach", str(linked))
    return scope, main, linked


# --- 1. ensure_free reclaims stale dirs and STOPS at the target -------------


def test_capacity_admission_keeps_the_workspace_it_is_acquiring(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from molt import artifact_index, disk_capacity

    root = tmp_path.resolve()
    active = root / "target" / "acquiring"
    idle = root / "target" / "idle"
    for target, age in ((active, 4), (idle, 3)):
        target.mkdir(parents=True)
        used_at = time.time() - age * 86400
        artifact_index.record_artifact(target, root=root, lease=None, used_at=used_at)
        os.utime(target, (used_at, used_at))

    def free_bytes(_path: Path) -> int:
        return 0 if active.exists() and idle.exists() else 100 * _GB

    monkeypatch.setattr(disk_capacity, "_default_measure_free_bytes", free_bytes)
    monkeypatch.setattr(disk_capacity, "_darwin_important_usage_bytes", free_bytes)
    monkeypatch.setattr(dg, "_default_free_fn", lambda path: lambda: free_bytes(path))
    dg.admit_build_capacity(
        (root / "target",),
        env={"CARGO_TARGET_DIR": str(active)},
        artifact_root=root,
    )

    assert active.is_dir()
    assert not idle.exists()


def test_pressure_reclaims_free_database_pages_and_preserves_live_rows(
    tmp_path: Path,
) -> None:
    from contextlib import closing
    from molt.cli.source_record_store import SourceRecordStore

    cache = tmp_path / ".molt_cache"
    store = SourceRecordStore(cache)
    assert store.put("module-lowering", "expired", b"x" * (3 << 20), generation="g")
    assert store.put("module-lowering", "live", b"reusable", generation="g")
    with store.maintenance(dry_run=False) as maintenance:
        rows = {row.key: row for row in maintenance.iter_lru(maintenance.inventory())}
        assert maintenance.remove([rows["expired"]]) == ("removed",)
        # Leave a backlog after the routine retention batch.
        maintenance.reclaim()
    before = store.path.stat().st_size

    def free_bytes() -> int:
        return before - store.path.stat().st_size

    def pressure(*, root: Path, apply: bool) -> dg.ReclaimResult:
        return dg.ensure_free(
            root=root,
            env={"MOLT_CACHE": str(cache)},
            config=_cfg(high_water_bytes=1 << 20, target_bytes=2 << 20),
            free_bytes_fn=free_bytes,
            log=False,
            apply=apply,
        )

    other_root = tmp_path / "other-artifacts"
    other_root.mkdir()
    assert pressure(root=other_root, apply=True).free_after == 0
    preview = pressure(root=tmp_path, apply=False)
    assert preview.free_after == 0
    assert store.path.stat().st_size == before

    result = pressure(root=tmp_path, apply=True)
    assert result.free_after >= 2 << 20
    assert "source-record-compaction" in result.phase_elapsed_s
    assert result.reclaimed == []
    assert result.errors == []
    connection = store._connect()
    assert connection is not None
    with closing(connection.execute("SELECT key, payload FROM records")) as rows:
        assert rows.fetchall() == [("live", b"reusable")]


def test_ensure_free_reclaims_stale_and_stops_at_target(tmp_path):
    now = 2_000_000.0
    sessions = tmp_path / "target" / "sessions"
    # Three stale session targets, 20 GB each, oldest first.
    d_old = sessions / "codex-oldest"
    d_mid = sessions / "codex-middle"
    d_new = sessions / "codex-newest"
    sized = {
        d_old: _make_dir(d_old, size_bytes=20 * _GB, age_s=100_000, now=now),
        d_mid: _make_dir(d_mid, size_bytes=20 * _GB, age_s=50_000, now=now),
        d_new: _make_dir(d_new, size_bytes=20 * _GB, age_s=20_000, now=now),
    }
    # The capacity feed starts at 10 GB, then publishes 20 GB more after each
    # retirement. Its second observation reaches 50 GB: stop before the newest.
    vol = _SimulatedVolume(start_free=10 * _GB, sized=sized)
    result = dg.ensure_free(
        root=str(tmp_path),
        config=_cfg(),
        free_bytes_fn=vol,
        now_fn=lambda: now,
        env={},
    )
    assert result.triggered is True
    reclaimed_paths = {Path(item["path"]) for item in result.reclaimed}
    # Oldest two gone; newest survives (target met after two).
    assert not d_old.exists()
    assert not d_mid.exists()
    assert d_new.exists()
    assert reclaimed_paths == {d_old.resolve(), d_mid.resolve()}
    assert result.free_after >= 40 * _GB  # target reached (re-read real free)
    assert vol() >= 40 * _GB


# --- 2a. an ACTIVE (recently-touched) dir is never reclaimed -----------------


def test_active_recent_dir_never_reclaimed(tmp_path):
    now = 2_000_000.0
    sessions = tmp_path / "target" / "sessions"
    stale = sessions / "codex-stale"
    active = sessions / "codex-active"
    sized = {
        stale: _make_dir(stale, size_bytes=5 * _GB, age_s=100_000, now=now),
        # Touched 5 seconds ago -> inside the 15-min min-idle window.
        active: _make_dir(active, size_bytes=100 * _GB, age_s=5, now=now),
    }
    vol = _SimulatedVolume(start_free=1 * _GB, sized=sized)
    result = dg.ensure_free(
        root=str(tmp_path),
        config=_cfg(),
        free_bytes_fn=vol,
        now_fn=lambda: now,
        env={},
    )
    # Even though the active dir is huge and free is critically low, it is never
    # touched; only the stale dir is reclaimed (and the target stays unmet).
    assert active.exists()
    assert not stale.exists()
    reasons = {Path(s["path"]): s["reason"] for s in result.skipped}
    assert active.resolve() in reasons
    assert "min ago" in reasons[active.resolve()]


# --- 2b. current session dir is protected -----------------------------------


def test_current_session_dir_never_reclaimed(tmp_path):
    now = 2_000_000.0
    sessions = tmp_path / "target" / "sessions"
    mine = sessions / "my-session"
    other = sessions / "codex-other"
    sized = {
        # BOTH are old, but "my-session" is the live MOLT_SESSION_ID.
        mine: _make_dir(mine, size_bytes=50 * _GB, age_s=100_000, now=now),
        other: _make_dir(other, size_bytes=5 * _GB, age_s=100_000, now=now),
    }
    vol = _SimulatedVolume(start_free=1 * _GB, sized=sized)
    result = dg.ensure_free(
        root=str(tmp_path),
        config=_cfg(),
        free_bytes_fn=vol,
        now_fn=lambda: now,
        env={"MOLT_SESSION_ID": "my-session"},
    )
    assert mine.exists()  # protected in-flight build of THIS process
    assert not other.exists()
    reasons = {Path(s["path"]): s["reason"] for s in result.skipped}
    assert reasons.get(mine.resolve()) == "protected"


@pytest.mark.usefixtures("developer_host_context")
def test_long_current_session_target_is_protected_by_its_real_name(tmp_path):
    now = 2_000_000.0
    session = "agent-unit-agent-440e87baa421421f9c0d6f2e-67518"
    sessions = tmp_path / "target" / "sessions"
    # RunContext names the pinned session's target; the guard must protect
    # that directory, not a path spelled from the raw session ID.
    mine = Path(
        dx.RunContext(tmp_path).canonical_env(
            {"PATH": "/usr/bin", "MOLT_SESSION_ID": session}, create_dirs=False
        )["CARGO_TARGET_DIR"]
    )
    assert mine.parent == sessions.resolve()
    other = sessions / "codex-other"
    sized = {
        mine: _make_dir(mine, size_bytes=50 * _GB, age_s=100_000, now=now),
        other: _make_dir(other, size_bytes=5 * _GB, age_s=100_000, now=now),
    }
    result = dg.ensure_free(
        root=str(tmp_path),
        config=_cfg(),
        free_bytes_fn=_SimulatedVolume(start_free=1 * _GB, sized=sized),
        now_fn=lambda: now,
        env={"MOLT_SESSION_ID": session},
    )

    assert mine.exists()
    assert not other.exists()
    reasons = {Path(s["path"]): s["reason"] for s in result.skipped}
    assert reasons.get(mine.resolve()) == "protected"


def test_explicit_active_target_nested_in_candidate_protects_parent(tmp_path):
    now = 2_000_000.0
    lane = tmp_path / "target" / "codex-active-parent"
    nested_target = lane / "nested-cargo-target"
    _make_cargo_target(lane, size_bytes=100 * _GB, age_s=100_000, now=now)
    nested_target.mkdir()
    os.utime(nested_target, (now - 100_000, now - 100_000))
    os.utime(lane, (now - 100_000, now - 100_000))
    result = dg.ensure_free(
        root=tmp_path,
        config=_cfg(),
        free_bytes_fn=_SimulatedVolume(1 * _GB, {lane: 100 * _GB}),
        now_fn=lambda: now,
        env={"CARGO_TARGET_DIR": str(nested_target)},
    )

    assert lane.exists()
    reasons = {Path(item["path"]): item["reason"] for item in result.skipped}
    assert reasons[lane.resolve()] == "protected"


def test_shared_target_parent_does_not_protect_independent_session_child(tmp_path):
    now = 2_000_000.0
    session = tmp_path / "target" / "sessions" / "old-independent"
    _make_dir(session, size_bytes=100 * _GB, age_s=100_000, now=now)
    result = dg.ensure_free(
        root=tmp_path,
        config=_cfg(),
        free_bytes_fn=_SimulatedVolume(1 * _GB, {session: 100 * _GB}),
        now_fn=lambda: now,
        env={"CARGO_TARGET_DIR": str(tmp_path / "target")},
    )

    assert not session.exists()
    assert {Path(item["path"]) for item in result.reclaimed} == {session.resolve()}


def test_registered_worktree_discovery_is_filesystem_only_and_scope_bounded(
    tmp_path, monkeypatch
):
    from tests.test_dx_run_context import _git

    scope, main, linked = _registered_worktree_scope(tmp_path)
    outside = tmp_path.parent / f"{tmp_path.name}-outside-worktree"
    _git(main, "worktree", "add", "-q", "--detach", str(outside))
    original = dg.git_directories

    def bounded(path):
        assert path != outside.resolve(), (
            "probed another project's checkout before scope admission"
        )
        return original(path)

    monkeypatch.setattr(dg, "git_directories", bounded)
    monkeypatch.setenv("PATH", str(tmp_path / "no-git-tools"))

    assert set(dg.registered_worktree_roots(main)) == {
        main.resolve(),
        linked.resolve(),
    }
    assert set(dg.reclaim_roots(main)) == {
        scope.resolve(),
        main.resolve(),
        linked.resolve(),
    }


@pytest.mark.parametrize(
    "name",
    [
        "metadata-α-é",
        pytest.param(
            " metadata ",
            marks=pytest.mark.skipif(os.name == "nt", reason="Win32 trims path spaces"),
        ),
        pytest.param(
            "metadata\r\nline",
            marks=pytest.mark.skipif(os.name == "nt", reason="Win32 forbids CR/LF"),
        ),
        pytest.param(
            b"metadata-\xff",
            marks=pytest.mark.skipif(os.name == "nt", reason="POSIX filesystem bytes"),
        ),
    ],
)
def test_separate_git_registration_preserves_path_bytes_without_guessing_main(
    tmp_path, monkeypatch, name
):
    from tests.test_dx_run_context import _git

    # Decode opaque POSIX bytes only after this case's platform admission.
    # Windows still exercises the Unicode registration row above.
    if isinstance(name, bytes):
        name = os.fsdecode(name)
    original = tmp_path / "initial-metadata"
    scope, main, linked = _registered_worktree_scope(
        tmp_path, separate_git_dir=original
    )
    common = tmp_path / name
    try:
        original.rename(common)
    except OSError as exc:
        if exc.errno == errno.EILSEQ and any(
            0xDC80 <= ord(char) <= 0xDCFF for char in name
        ):
            pytest.skip(f"fixture filesystem rejects non-UTF8 path bytes: {exc}")
        raise
    for checkout in (main, linked):
        pointer = checkout / ".git"
        recorded = pointer.read_bytes()
        # Git's pointer format uses forward slashes on Windows too. Keep
        # POSIX byte names through the filesystem codec rather than UTF-8.
        original_git = os.fsencode(original.as_posix())
        common_git = os.fsencode(common.as_posix())
        assert recorded.count(original_git) == 1
        # Git marks this file hidden on Windows. Update the existing file,
        # preserving that attribute, instead of CREATE_ALWAYS through wb.
        with pointer.open("r+b") as stream:
            stream.write(recorded.replace(original_git, common_git))
            stream.truncate()
    # Git validates the relocated records from ordinary checkout argv. This
    # also exercises POSIX bytes unsupported by the command-JSON transport.
    assert _git(main, "status", "--porcelain") == ""
    assert _git(linked, "status", "--porcelain") == ""
    monkeypatch.setenv("PATH", str(tmp_path / "no-git-tools"))

    # A separate common directory does not declare its parent as a checkout.
    assert dg.registered_worktree_roots(main) == (linked.resolve(),)
    assert dg.registered_worktree_roots(linked) == (linked.resolve(),)
    assert set(dg.reclaim_roots(main)) == {
        scope.resolve(),
        main.resolve(),
        linked.resolve(),
    }


@pytest.mark.parametrize("broken", ["forward", "reverse", "common"])
def test_broken_worktree_registration_never_authorizes_its_target_deletion(
    tmp_path, broken
):
    _, main, linked = _registered_worktree_scope(tmp_path)
    admin = dg.git_directories(linked)[0]
    if broken == "forward":
        (linked / ".git").write_bytes(b"GITDIR: " + os.fsencode(admin) + b"\n")
    elif broken == "reverse":
        (admin / "gitdir").write_bytes(os.fsencode(linked / "wrong-leaf") + b"\n")
    else:
        other = tmp_path / "unrelated-common"
        other.mkdir()
        (admin / "commondir").write_bytes(os.fsencode(other) + b"\n")
    now = 2_000_000.0
    target = linked / "target" / "sessions" / "keep"
    _make_dir(target, size_bytes=100 * _GB, age_s=100_000, now=now)

    assert linked.resolve() not in dg.registered_worktree_roots(main)
    result = dg.ensure_free(
        root=main,
        config=_cfg(),
        free_bytes_fn=_SimulatedVolume(1 * _GB, {target: 100 * _GB}),
        now_fn=lambda: now,
        env={},
    )
    assert result.reclaimed == []
    assert (target / "artifact.bin").read_bytes() == b"\0" * 4096
    assert (linked / "tracked").read_text(encoding="utf-8") == "source\n"


def test_malformed_root_git_metadata_refuses_before_deleting_any_target(tmp_path):
    _, main, _ = _registered_worktree_scope(tmp_path)
    (main / ".git" / "HEAD").unlink()
    now = 2_000_000.0
    target = main / "target" / "sessions" / "keep"
    _make_dir(target, size_bytes=100 * _GB, age_s=100_000, now=now)

    with pytest.raises(ValueError, match="stale Git checkout metadata"):
        dg.ensure_free(
            root=main,
            config=_cfg(),
            free_bytes_fn=_SimulatedVolume(1 * _GB, {target: 100 * _GB}),
            now_fn=lambda: now,
            env={},
        )
    assert (target / "artifact.bin").read_bytes() == b"\0" * 4096


def test_ensure_free_reclaims_across_registered_worktrees_only(tmp_path):
    scope, main, linked = _registered_worktree_scope(tmp_path)
    now = 2_000_000.0
    main_session = main / "target" / "sessions" / "main-old"
    linked_session = linked / "target" / "sessions" / "linked-old"
    unregistered_session = (
        scope / "worktrees" / "unregistered" / "target" / "sessions" / "keep"
    )
    sized = {
        main_session: _make_dir(
            main_session, size_bytes=20 * _GB, age_s=100_000, now=now
        ),
        linked_session: _make_dir(
            linked_session, size_bytes=20 * _GB, age_s=90_000, now=now
        ),
        unregistered_session: _make_dir(
            unregistered_session, size_bytes=100 * _GB, age_s=200_000, now=now
        ),
    }
    # A sibling checkout cannot self-authorize merely by containing its own
    # repository metadata; only the canonical repo's registration is trusted.
    (scope / "worktrees" / "unregistered" / ".git").mkdir()
    result = dg.ensure_free(
        root=main,
        config=_cfg(),
        free_bytes_fn=_SimulatedVolume(1 * _GB, sized),
        now_fn=lambda: now,
        env={},
    )

    assert not main_session.exists()
    assert not linked_session.exists()
    assert unregistered_session.exists()
    assert linked.resolve() in {Path(path) for path in result.scope_roots}


def test_terminal_parent_watched_pid_cannot_retire_nested_marker(tmp_path):
    markers = tmp_path / "tmp" / "memory_guard" / "active"
    markers.mkdir(parents=True)
    nested = _guard_marker(markers, 7, "child_running")
    os.utime(nested, (100.0, 100.0))
    parent = _guard_marker(markers, 1, "completed")
    payload = json.loads(parent.read_text(encoding="utf-8"))
    payload["termination_reports"] = [{"watched_pids": [7]}]
    parent.write_text(json.dumps(payload), encoding="utf-8")
    os.utime(parent, (200.0, 200.0))

    assert dg._guard_protection((tmp_path,)).scopes


def test_incident_capsules_in_active_directory_do_not_claim_guard_custody(tmp_path):
    markers = tmp_path / "tmp" / "memory_guard" / "active"
    markers.mkdir(parents=True)
    (markers / "manual-death-capsule.json").write_text(
        '{"status":"starting","command":"cargo test"}\n', encoding="utf-8"
    )

    assert not dg._guard_protection((tmp_path,)).scopes


@pytest.mark.parametrize("operation", ["gc", "pressure"])
@pytest.mark.parametrize(
    "state",
    [
        "live",
        "coordinate-free",
        "inconclusive",
        "orphan",
        "legacy",
        "cwd-only",
        "invalid-scope",
        "snapshot-error",
    ],
)
def test_guard_coordinates_keep_only_the_commands_checkout_and_session(
    tmp_path, monkeypatch, operation, state
):
    from types import SimpleNamespace
    from molt import checkout_state as cs, process_model
    from tests.process_guard_common import current_thread_only

    ext, projects, env = _checkout_family(tmp_path)
    a, b = projects / "a", projects / "b"
    a.mkdir()
    b.mkdir()
    a_roots, b_roots = _checkout_state(ext, a), _checkout_state(ext, b)
    cs.stamp_checkout_state(a, env)
    cs.stamp_checkout_state(b, env)
    # A live lease is never retired (HF-1047): both checkouts are gone, so
    # only the guard decides which Cargo target stays.
    a.rmdir()
    b.rmdir()
    active, active_control = _session(ext, a, "active")
    idle, idle_control = _session(ext, a, "idle")
    b_session, _ = _session(ext, b, "idle")
    scratch_a = cs.scratch_state_root(ext / "tmp", owner=a)
    scratch_b = cs.scratch_state_root(ext / "tmp", owner=b)
    declared = ext / "tmp/operator-output"
    declared.mkdir()
    now = 2_000_000_000.0
    for path in (*a_roots.values(), *b_roots.values(), scratch_a, scratch_b, declared):
        _age_scratch_tree(path, now - 40 * DAY)

    pid = 8181
    samples = {
        os.getpid(): SimpleNamespace(pid=os.getpid(), pgid=None, started_at_ns=99),
    }
    if state in {"live", "coordinate-free", "legacy"}:
        samples[pid] = SimpleNamespace(pid=pid, pgid=pid, started_at_ns=pid * 100)

    def snapshot():
        if state == "snapshot-error":
            raise process_model.ProcessSnapshotError("fixture snapshot unavailable")
        return samples

    monkeypatch.setattr(
        process_model,
        "sample_processes",
        current_thread_only(snapshot, process_model.sample_processes),
    )
    markers = ext / "tmp/memory_guard/active"
    markers.mkdir(parents=True)
    scope = {
        "checkout": str(a),
        "paths": []
        if state == "coordinate-free"
        else [
            str(a),
            str(active),
            str(scratch_a),
            str(declared / "result.json"),
        ],
    }
    if state == "invalid-scope":
        scope["paths"] = ["relative-coordinate"]
    fields = {
        "artifact_scope": scope,
        "child_launch_state": "pending" if state == "inconclusive" else "recorded",
        "child_process": (
            None
            if state == "inconclusive"
            else {"pid": pid + 1000, "started_at_ns": pid * 100 + 1, "pgid": pid + 1000}
        ),
    }
    if state == "legacy":
        fields.pop("artifact_scope")
        fields.update(path=str(a / "tools/memory_guard.py"), cwd=str(active / "deep"))
    elif state == "cwd-only":
        fields.pop("artifact_scope")
        fields.update(cwd=str(scratch_a / "deep"))
        fields.update(child_launch_state="pending", child_process=None)
    marker = _guard_marker(markers, pid, "child_running", **fields)
    if operation == "gc":
        result = _gc(ext, env, now)
    else:
        result = dg.ensure_free(
            root=ext,
            env=env,
            config=_cfg(),
            now_fn=lambda: now,
            free_bytes_fn=lambda: 0,
            log=False,
        )

    assert not b_roots["cargo-target"].exists(), "checkout B must stay collectible"
    assert not b_session.exists()
    kept = state not in {"orphan", "cwd-only"}
    assert a_roots["cargo-target"].exists() == kept
    assert active.exists() == kept
    assert active_control.exists() == kept
    assert idle.exists() == (state in {"coordinate-free", "invalid-scope"}), (
        "idle sibling session is independent"
    )
    assert idle_control.exists() == (state in {"coordinate-free", "invalid-scope"})
    if operation == "gc":
        assert scratch_a.exists() == (state != "orphan")
        assert not scratch_b.exists(), "checkout B's scratch must stay collectible"
        assert declared.exists() == (
            state in {"live", "inconclusive", "snapshot-error"}
        )
    if state == "orphan":
        assert result.custody == [], "an observed stale orphan protects nothing"
    else:
        assert len(result.custody) == 1
        (report,) = result.custody
        (record,) = report["records"]
        assert record["marker"] == str(marker)
        assert record["coordinate_free"] == (
            state in {"coordinate-free", "invalid-scope"}
        )
        if state == "inconclusive":
            assert record["state"] == "ambiguous"
            assert record["reason"] == "child_launch_identity_unpublished"
            assert f"--release {marker} --apply" in record["release_command"]
        if state in {"invalid-scope", "snapshot-error"}:
            assert record["operator_action_required"]
            assert record["reason"].startswith(
                "marker_invalid:"
                if state == "invalid-scope"
                else "snapshot_unavailable:"
            )
    assert marker.exists(), "collection observes custody; it never releases a marker"


@pytest.mark.parametrize("kind", ["checkout-state", "session-target", "scratch"])
def test_guard_coordinate_is_rechecked_under_retirement_lock(
    tmp_path, monkeypatch, kind
):
    from molt import checkout_state as cs

    ext, projects, env = _checkout_family(tmp_path)
    a, b = projects / "a", projects / "b"
    a.mkdir()
    b.mkdir()
    if kind == "scratch":
        kept = cs.scratch_state_root(ext / "tmp", owner=a)
        other = cs.scratch_state_root(ext / "tmp", owner=b)
    else:
        a_roots, b_roots = _checkout_state(ext, a), _checkout_state(ext, b)
        cs.stamp_checkout_state(a, env)
        cs.stamp_checkout_state(b, env)
        if kind == "session-target":
            kept, _ = _session(ext, a, "selected")
            other, _ = _session(ext, b, "selected")
        else:
            kept, other = a_roots["cargo-target"], b_roots["cargo-target"]
            # Only a removed owner retires a Cargo target outside a shortfall.
            a.rmdir()
            b.rmdir()
    now = 2_000_000_000.0
    if kind == "session-target":
        # The fake clock must keep enclosing checkout targets current, so
        # the planner reaches the individual session's retirement boundary.
        _last_used([*a_roots.values(), *b_roots.values()], 0, now)
    _age_scratch_tree(kept, now - 40 * DAY)
    _age_scratch_tree(other, now - 40 * DAY)
    started = False

    def start_marker():
        nonlocal started
        if not started:
            started = True
            markers = ext / "tmp/memory_guard/active"
            markers.mkdir(parents=True)
            _guard_marker(
                markers,
                8181,
                "spawn_pending",
                artifact_scope={"checkout": str(a), "paths": [str(kept)]},
            )

    if kind == "scratch":
        from contextlib import contextmanager

        # A stamped root is planned from its stamp without a walk; the guard
        # starts after planning, once retirement holds the exclusive lock.
        retirement = cs.checkout_state_retirement

        @contextmanager
        def lock_then_launch(path, **kwargs):
            with retirement(path, **kwargs) as exclusive:
                if path == kept:
                    start_marker()
                yield exclusive

        monkeypatch.setattr(cs, "checkout_state_retirement", lock_then_launch)
    elif kind == "checkout-state":
        from molt import artifact_index

        retire_target = artifact_index._retire

        def launch_then_retire_target(
            candidate: artifact_index.Decision, *args: object, **kwargs: object
        ) -> tuple[artifact_index.Decision, int]:
            if candidate.record.path == kept:
                start_marker()
            return retire_target(candidate, *args, **kwargs)

        monkeypatch.setattr(artifact_index, "_retire", launch_then_retire_target)
    else:
        retire = dg._retire_candidate

        def launch_then_retire(candidate, *args, **kwargs):
            if candidate.path == kept:
                assert not candidate.guard_active
                start_marker()
            return retire(candidate, *args, **kwargs)

        monkeypatch.setattr(dg, "_retire_candidate", launch_then_retire)
    result = _gc(ext, env, now)
    assert started
    assert kept.is_dir(), "a launch after planning must keep its exact coordinate"
    assert not other.exists(), "the late guard must not keep a foreign checkout"
    assert result.custody


@pytest.mark.parametrize("operation", ["gc", "pressure"])
def test_guard_coordinate_does_not_keep_idle_legacy_targets_in_its_own_checkout(
    tmp_path, operation
):
    now = 2_000_000_000.0
    active = tmp_path / "target/codex-active"
    idle = tmp_path / "target/codex-idle"
    for target in (active, idle):
        _make_cargo_target(target, size_bytes=4096, age_s=40 * DAY, now=now)
    markers = tmp_path / "tmp/memory_guard/active"
    markers.mkdir(parents=True)
    _guard_marker(
        markers,
        8181,
        "spawn_pending",
        artifact_scope={"checkout": str(tmp_path), "paths": [str(active)]},
    )
    if operation == "gc":
        _gc(tmp_path, {}, now)
    else:
        dg.ensure_free(
            root=tmp_path,
            env={},
            config=_cfg(),
            now_fn=lambda: now,
            free_bytes_fn=lambda: 0,
            log=False,
        )
    assert active.is_dir()
    # An unleased target retires only under a shortfall (HF-1047).
    assert idle.exists() == (operation == "gc"), (
        "a named target must not keep its idle sibling"
    )


@pytest.mark.parametrize("session", [False, True])
@pytest.mark.parametrize("marker_owner", ["checkout", "namespace"])
def test_build_control_keeps_its_owner_after_its_target_retires(
    tmp_path, session, marker_owner
):
    from molt import checkout_state as cs

    ext, projects, env = _checkout_family(tmp_path)
    checkout = projects / "lane"
    checkout.mkdir()
    roots = _checkout_state(ext, checkout)
    cs.stamp_checkout_state(checkout, env)
    target, control = (
        _session(ext, checkout, "selected")
        if session
        else (roots["cargo-target"], roots["build-control"])
    )
    markers = ext / "tmp/memory_guard/active"
    markers.mkdir(parents=True)
    fields = (
        {"artifact_scope": {"checkout": str(checkout), "paths": []}}
        if marker_owner == "checkout"
        else {}
    )
    _guard_marker(markers, 8181, "spawn_pending", **fields)
    protection = dg._guard_protection((ext,))
    _historical_retirement(
        target, ext, reason="gc", owner=str(checkout), kind="scratch"
    )
    assert not target.exists()
    assert protection.protects(control, ext) == (marker_owner == "checkout"), (
        "a control's target owner survives target retirement; it never becomes namespace-owned"
    )
    retirement = _historical_retirement(
        control, ext, reason="gc", owner=str(target), kind="scratch"
    )
    assert protection.protects(retirement.original, ext, recorded_owner=target) == (
        marker_owner == "checkout"
    )


@pytest.mark.parametrize(
    "rule",
    [
        "checkout",
        "session",
        "scratch",
        "foreign-checkout",
        "foreign-session",
        "coordinate-free",
        "inconclusive",
        "orphan",
        "report",
    ],
)
def test_guard_coordinate_rules_have_independent_mutation_oracles(
    tmp_path, monkeypatch, rule
):
    from dataclasses import replace
    from tests.process_guard_common import current_thread_only
    from tools.memory_guard_core import active_custody

    protects = dg._GuardProtection.protects

    def mutant(self, path, owner_root, **kwargs):
        if rule == "foreign-checkout":
            return True
        if rule == "foreign-session" and dg.is_session_target(path, owner_root):
            return True
        if rule == "checkout" and path.parent.name == "checkouts":
            return False
        if rule == "session" and dg.is_session_target(path, owner_root):
            return False
        if rule == "scratch" and path.parent.name == "tmp":
            return False
        if rule == "coordinate-free":
            return False
        return protects(self, path, owner_root, **kwargs)

    if rule == "inconclusive":
        observe = active_custody.observe_custody
        monkeypatch.setattr(
            active_custody,
            "observe_custody",
            current_thread_only(
                lambda *a, **kw: replace(observe(*a, **kw), state="closed"), observe
            ),
        )
    elif rule == "orphan":
        observe = active_custody.observe_custody
        monkeypatch.setattr(
            active_custody,
            "observe_custody",
            current_thread_only(
                lambda *a, **kw: replace(observe(*a, **kw), state="live"), observe
            ),
        )
    elif rule == "report":
        monkeypatch.setattr(dg._GuardProtection, "report", lambda _: [])
    else:
        monkeypatch.setattr(dg._GuardProtection, "protects", mutant)
    state = rule if rule in {"coordinate-free", "inconclusive", "orphan"} else "live"
    with pytest.raises(AssertionError):
        test_guard_coordinates_keep_only_the_commands_checkout_and_session(
            tmp_path, monkeypatch, "gc", state
        )


# --- 2c. a lock-held dir is never reclaimed (real held lock) ----------------


@pytest.mark.parametrize("lock_name", [".cargo-lock", ".cargo-build-lock"])
@pytest.mark.parametrize(
    "profile",
    [
        "",
        "debug",
        "wasm32-wasip1/release",
        "sessions/shard-7/debug",
        "sessions/shard-7/wasm32-wasip1/release",
        ".molt-toolchains/0123abcd/dev-fast",
        ".molt-toolchains/0123abcd/wasm32-wasip1/dev-fast",
        "sessions/shard-7/.molt-toolchains/0123abcd/dev-fast",
        "sessions/shard-7/.molt-toolchains/0123abcd/wasm32-wasip1/dev-fast",
    ],
)
def test_lock_held_dir_never_reclaimed(tmp_path, profile, lock_name):
    now = 2_000_000.0
    d = tmp_path / "target" / "codex-building"
    d.mkdir(parents=True)
    (d / "artifact.bin").write_bytes(b"\0" * 4096)
    (d / "CACHEDIR.TAG").write_bytes(b"\0")  # Cargo's marker, never the name.
    lock_path = d / profile / lock_name
    lock_path.parent.mkdir(parents=True, exist_ok=True)
    lock_path.write_bytes(b"\0")
    # The held lock is the only live signal: the whole tree is old.
    for path in (d, *d.rglob("*")):
        os.utime(path, (now - 100_000, now - 100_000))

    handle = open(lock_path, "a+b")
    got_lock = False
    try:
        try:
            if os.name == "nt":
                import msvcrt

                handle.seek(0)
                msvcrt.locking(handle.fileno(), msvcrt.LK_NBLCK, 1)
            else:
                import fcntl

                fcntl.flock(handle.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
            got_lock = True
        except OSError:
            got_lock = False
        if not got_lock:
            pytest.skip("could not establish a held lock on this platform")

        # The guard's probe must observe the held lock.
        assert dg.build_lock_held(d) is True
        vol = _SimulatedVolume(start_free=1 * _GB, sized={d: 100 * _GB})
        result = dg.ensure_free(
            root=str(tmp_path),
            config=_cfg(),
            free_bytes_fn=vol,
            now_fn=lambda: now,
            env={},
        )
        assert d.exists()  # never reclaim an actively-locked build dir
        reasons = {Path(s["path"]): s["reason"] for s in result.skipped}
        assert reasons.get(d.resolve()) == "lock-held"
    finally:
        try:
            if got_lock:
                if os.name == "nt":
                    import msvcrt

                    handle.seek(0)
                    msvcrt.locking(handle.fileno(), msvcrt.LK_UNLCK, 1)
                else:
                    import fcntl

                    fcntl.flock(handle.fileno(), fcntl.LOCK_UN)
        finally:
            handle.close()
    assert dg.build_lock_held(d) is False
    released = dg.ensure_free(
        root=str(tmp_path),
        config=_cfg(),
        free_bytes_fn=vol,
        now_fn=lambda: now,
        env={},
    )
    assert str(d.resolve()) in _reclaimed(released)
    assert not d.exists()


# --- 3. AGENT-SAFETY source scan: zero process-actuation tokens -------------


# Forbidden identifiers in EXECUTABLE code (docstrings/comments/strings are
# excluded via tokenize, so the module may DESCRIBE what it does not do). Mirrors
# pact's test_no_actuation_capability: prove the module cannot touch a process.
_FORBIDDEN_CODE_NAMES = frozenset(
    {
        "Popen",
        "subprocess",
        "kill",
        "killpg",
        "pkill",
        "taskkill",
        "TerminateProcess",
        "terminate",
        "signal",
        "SIGTERM",
        "SIGKILL",
        "SIGINT",
        "psutil",
        "CreateProcess",
        "system",  # os.system
        "spawn",
        "spawnv",
        "execv",
        "execve",
    }
)


def _name_tokens_from_source(source: str) -> set[str]:
    names: set[str] = set()
    reader = io.BytesIO(source.encode("utf-8")).readline
    for tok in tokenize.tokenize(reader):
        if tok.type == tokenize.NAME:
            names.add(tok.string)
    return names


def _code_name_tokens(path: Path) -> set[str]:
    return _name_tokens_from_source(path.read_text(encoding="utf-8"))


def test_agent_safety_source_scan():
    """The module's CODE contains no process-actuation capability at all."""
    module_path = Path(dg.__file__)
    names = _code_name_tokens(module_path)
    offenders = sorted(names & _FORBIDDEN_CODE_NAMES)
    assert not offenders, (
        f"disk_guard.py must be AGENT-SAFE: found process-actuation identifiers "
        f"in executable code: {offenders}. The disk guard must NEVER be able to "
        f"touch a process (it reclaims disk only)."
    )


def test_agent_safety_no_process_imports():
    """Belt-and-suspenders: the imported module exposes no process primitives."""
    for attr in ("subprocess", "signal", "psutil"):
        assert not hasattr(dg, attr), f"disk_guard must not import {attr}"


def test_agent_safety_scanner_has_teeth():
    """The scanner MUST detect a synthetic process-kill -- a gate that cannot
    fail certifies nothing (M05). If disk_guard.py ever grew a real kill, this
    same scan would catch it."""
    malicious = (
        "import subprocess, signal, os\n"
        "def reap(pid):\n"
        "    os.kill(pid, signal.SIGTERM)\n"
        "    subprocess.Popen(['taskkill', '/F', '/PID', str(pid)])\n"
    )
    names = _name_tokens_from_source(malicious)
    caught = names & _FORBIDDEN_CODE_NAMES
    assert {"subprocess", "signal", "kill", "Popen", "SIGTERM"} <= caught


# --- 4. idempotence and visible measurement failures -----------------------


def test_idempotent_above_high_water_is_noop(tmp_path):
    now = 2_000_000.0
    d = tmp_path / "target" / "sessions" / "codex-stale"
    _make_dir(d, size_bytes=20 * _GB, age_s=100_000, now=now)
    # Already above the high-water: must be a no-op, dir untouched, twice.
    for _ in range(2):
        result = dg.ensure_free(
            root=str(tmp_path),
            config=_cfg(),
            free_bytes_fn=lambda: 30 * _GB,
            now_fn=lambda: now,
            env={},
        )
        assert result.triggered is False
        assert result.reclaimed == []
        assert d.exists()


# --- 5. hard safety rail: refuse to delete shared/out-of-set dirs -----------


def test_assert_safe_refuses_shared_target_dirs(tmp_path):
    root = tmp_path
    (root / "target" / "debug").mkdir(parents=True)
    (root / "target" / "x86_64-pc-windows-msvc").mkdir(parents=True)
    (root / "wt-somelane").mkdir(parents=True)  # a worktree checkout
    for shared in (
        root / "target" / "debug",
        root / "target" / "x86_64-pc-windows-msvc",
        root / "wt-somelane",
        root,  # the root itself
    ):
        with pytest.raises(ValueError):
            dg.assert_safe_to_delete(shared, root)


def test_assert_safe_allows_reclaimable(tmp_path):
    root = tmp_path
    lane = root / "target" / "codex-lane"
    sess = root / "target" / "sessions" / "s1"
    lane.mkdir(parents=True)
    sess.mkdir(parents=True)
    # Must not raise.
    dg.assert_safe_to_delete(sess, root)
    # A name glob no longer selects a Cargo target; its artifact record does.
    with pytest.raises(ValueError):
        dg.assert_safe_to_delete(lane, root)


# --- 6. gate-liveness canary -------------------------------------------------


def test_selftest_canaries_all_live():
    results = dg.selftest()
    dead = [name for name, ok in results if not ok]
    assert not dead, f"dead disk_guard canaries: {dead}"
    assert len(results) >= 8


def test_owner_retirement_skips_the_idle_window_never_a_lock_or_protection():
    target = Path("/x/target/checkouts/alpha-0123456789ab")
    used_now = dg.Candidate(target, "checkout-state", mtime=1_000_000.0)
    assert dg.decide_owner_reclaim(used_now) == (True, "owner-retired")
    locked = dg.Candidate(target, "checkout-state", mtime=0.0, lock_held=True)
    assert dg.decide_owner_reclaim(locked) == (False, "lock-held")
    # A protected session inside the target keeps the target.
    running = target / "sessions" / "shard-7"
    assert dg.decide_owner_reclaim(used_now, protected=[running]) == (
        False,
        "protected",
    )


@pytest.mark.parametrize("name", ["ordinary", "OneDrive - selected artifacts"])
def test_root_selection_requires_explicit_custody(
    tmp_path, name, unbound_checkout_family
):
    selected = tmp_path / name
    selected.mkdir()
    unrelated = tmp_path / "unrelated"
    unrelated.mkdir()
    assert (
        dg.resolve_root(selected, env={"MOLT_EXT_ROOT": str(unrelated)})
        == selected.resolve()
    )
    assert dg.resolve_root(env={"MOLT_EXT_ROOT": str(selected)}) == selected.resolve()
    with pytest.raises(SystemExit, match="could not resolve the artifact root"):
        dg.resolve_root(env={})
    with pytest.raises(SystemExit):
        dg.resolve_root(Path(tmp_path.anchor), env={})


def test_out_of_tree_markers_protect_a_checkout_that_is_its_own_root(
    tmp_path, monkeypatch
):
    import tempfile

    from molt import custody_layout

    host_tmp = tmp_path / "host-tmp"
    host_tmp.mkdir()
    monkeypatch.setattr(tempfile, "tempdir", str(host_tmp))
    clone = tmp_path / "clone"
    clone.mkdir()
    # A plain clone that is its own artifact root keeps guard state out of
    # its tree; the reclaimer must still see that guard.
    markers = custody_layout.out_of_tree_scratch_root(clone) / "memory_guard"
    markers = markers / "active"
    markers.mkdir(parents=True)
    _guard_marker(markers, 1, "child_running")

    assert not (clone / "tmp").exists()
    assert dg._guard_protection((clone,)).scopes


# --- HF-313: checkout state retires by last use and by its removed owner ------

HOUR, DAY = 3600.0, 86400.0


def _checkout_state(ext: Path, checkout: Path) -> dict[str, Path]:
    """Materialize each state root through the producer that places it."""
    env = {"MOLT_EXT_ROOT": str(ext)}
    roots = {
        "cargo-target": dx.cargo_target_dir_for_artifact_root(
            ext, None, source_root=checkout
        ),
        "pytest-cache": checkout_state.checkout_scratch_state_dir(
            "pytest-cache", checkout, env
        ),
        "hypothesis-home": checkout_state.checkout_scratch_state_dir(
            "hypothesis-home", checkout, env
        ),
    }
    from molt.build_state_layout import build_state_root

    roots["build-control"] = build_state_root(
        project_root=checkout,
        cargo_target=roots["cargo-target"],
        environment=env,
    )
    for root in roots.values():
        root.mkdir(parents=True)
        (root / "payload.bin").write_bytes(b"\0" * 64)
    # Cargo marks every target it creates; the collector finds targets by it.
    (roots["cargo-target"] / "CACHEDIR.TAG").write_bytes(b"\0")
    return roots


def _checkout_family(tmp_path: Path) -> tuple[Path, Path, dict[str, str]]:
    ext = tmp_path / "artifacts"
    projects = tmp_path / "projects"
    ext.mkdir()
    projects.mkdir()
    return ext, projects, {"MOLT_EXT_ROOT": str(ext)}


def _last_used(roots, seconds_ago: float, now: float) -> None:
    """Age ordinary fixture-owned roots and their direct activity entries."""
    from molt import artifact_index

    stamp = now - seconds_ago
    for root in roots:
        # A Cargo target's last use is its artifact record's (HF-1047).
        located = artifact_index.indexed_target(root)
        if located is not None and located[0] == Path(os.path.abspath(root)):
            artifact_index.touch_artifact(located[0], root=located[1], at=stamp)
        metadata = checkout_state._state_metadata_root(root)
        paths = [*root.iterdir(), root]
        if metadata != root and metadata.is_dir():
            paths.extend((*metadata.iterdir(), metadata))
        for path in paths:
            os.utime(path, (stamp, stamp))


def _gc(ext: Path, env: dict[str, str], now: float):
    return dg.gc(root=ext, config=_cfg(), env=env, now_fn=lambda: now, log=False)


def _reclaimed(result) -> set[str]:
    return {row["path"] for row in result.reclaimed}


def _resolved(roots) -> set[str]:
    return {str(path.resolve()) for path in roots}


def test_producers_place_checkout_state_where_the_guard_looks(tmp_path):
    from molt import artifact_index

    ext, projects, env = _checkout_family(tmp_path)
    checkout = projects / "alpha"
    checkout.mkdir()
    roots = _checkout_state(ext, checkout)
    found = {
        state.kind: state.path
        for state in checkout_state.checkout_state_roots(checkout, env)
    }
    assert found == {kind: path.resolve() for kind, path in roots.items()}
    # The Cargo target is the artifact collector's, found by Cargo's marker.
    assert {p.resolve() for p in dg._checkout_state_dirs(ext)} == (
        set(found.values()) - {found["cargo-target"]}
    )
    assert found["cargo-target"] in artifact_index.cargo_targets(ext)
    for kind, path in found.items():
        assert checkout_state.checkout_state_kind_of(path, ext.resolve()) == kind


def test_a_removed_checkouts_state_retires_after_the_protection_window(tmp_path):
    ext, projects, env = _checkout_family(tmp_path)
    gone, recent, live = projects / "gone", projects / "recent", projects / "live"
    for checkout in (gone, recent, live):
        checkout.mkdir()
    gone_roots = _checkout_state(ext, gone)
    recent_roots = _checkout_state(ext, recent)
    live_roots = _checkout_state(ext, live)
    # A root without an owner record has no proven owner, even if it is gone.
    unrecorded = _checkout_state(ext, projects / "never-stamped")
    for checkout in (gone, recent, live):
        stamped = checkout_state.stamp_checkout_state(checkout, env)
        assert len(stamped) == len(gone_roots)
    gone.rmdir()
    recent.rmdir()
    now = time.time()
    _last_used([*gone_roots.values(), *live_roots.values()], 3 * HOUR, now)
    _last_used(unrecorded.values(), 3 * HOUR, now)
    _last_used(recent_roots.values(), 1 * HOUR, now)

    result = _gc(ext, env, now)

    assert _reclaimed(result) == _resolved(gone_roots.values())
    assert {row["kind"] for row in result.reclaimed} == {
        "checkout-state",
        "cargo-target",
    }
    kept = (*recent_roots.values(), *live_roots.values(), *unrecorded.values())
    assert all(path.is_dir() for path in kept)
    assert _gc(ext, env, now).reclaimed == []


def test_a_checkout_removed_with_its_parent_retires_after_the_protection_window(
    tmp_path: Path,
) -> None:
    # A Molt test's checkout lives under its pytest basetemp, inside the
    # artifact root, and pytest removes the whole basetemp. On 2026-11-12,
    # 1,029 of the artifact volume's 1,066 owner records named such checkouts
    # and none retired before the max age, because each parent went too.
    import shutil

    ext, _projects, env = _checkout_family(tmp_path)
    basetemp = ext / "pytest-basetemp"
    gone = basetemp / "test_case0" / "project"
    gone.mkdir(parents=True)
    roots = _checkout_state(ext, gone)
    assert len(checkout_state.stamp_checkout_state(gone, env)) == len(roots)
    shutil.rmtree(basetemp)
    now = time.time()
    _last_used(roots.values(), 1 * HOUR, now)
    assert _gc(ext, env, now).reclaimed == []  # inside the protection window
    _last_used(roots.values(), 3 * HOUR, now)

    assert _reclaimed(_gc(ext, env, now)) == _resolved(roots.values())


def test_any_checkout_state_retires_once_unused_past_the_max_age(tmp_path):
    ext, projects, env = _checkout_family(tmp_path)
    old, young = projects / "old", projects / "young"
    old.mkdir()
    young.mkdir()
    old_roots = _checkout_state(ext, old)
    young_roots = _checkout_state(ext, young)
    checkout_state.stamp_checkout_state(old, env)
    checkout_state.stamp_checkout_state(young, env)
    # A root from before stamps existed ages by its own activity.
    legacy = _checkout_state(ext, projects / "legacy")
    now = time.time()
    _last_used([*old_roots.values(), *legacy.values()], 31 * DAY, now)
    _last_used(young_roots.values(), 29 * DAY, now)

    result = _gc(ext, env, now)

    def aged(roots: Mapping[str, Path]) -> list[Path]:
        # Age never retires a Cargo target: only a removed owner or a
        # measured shortfall does (HF-1047).
        return [path for kind, path in roots.items() if kind != "cargo-target"]

    # The owner of `old` still exists: an unused cache retires anyway.
    assert _reclaimed(result) == _resolved([*aged(old_roots), *aged(legacy)])
    assert all(path.is_dir() for path in young_roots.values())
    assert old_roots["cargo-target"].is_dir() and legacy["cargo-target"].is_dir()
    shorter = {**env, checkout_state.MAX_AGE_ENV: "28"}
    assert _reclaimed(_gc(ext, shorter, now)) == _resolved(aged(young_roots))


@pytest.mark.parametrize(
    "name",
    [
        "MOLT_CHECKOUT_STATE_MAX_AGE_DAYS",
        "MOLT_SESSION_TARGET_IDLE_HOURS",
        "MOLT_AGENT_EVIDENCE_IDLE_DAYS",
        "MOLT_SCRATCH_IDLE_DAYS",
    ],
)
# 0.05 days and 0.05 hours both undercut the two-hour protection window.
@pytest.mark.parametrize("raw", ["0", "-3", "soon", "nan", "inf", "0.05"])
def test_an_invalid_idle_limit_fails_the_collection(tmp_path, name, raw):
    ext, _projects, env = _checkout_family(tmp_path)
    with pytest.raises(ValueError, match=name):
        _gc(ext, {**env, name: raw}, 0.0)


def test_an_idle_limit_may_equal_the_protection_window():
    limits = checkout_state.retention_limits(
        {checkout_state.SESSION_IDLE_ENV: "2", checkout_state.MAX_AGE_ENV: "1"}
    )
    assert limits == checkout_state.RetentionLimits(
        max_age_s=DAY, session_idle_s=checkout_state.PROTECTION_WINDOW_S
    )
    assert checkout_state.retention_limits({}) == checkout_state.RetentionLimits(
        max_age_s=30 * DAY, session_idle_s=6 * HOUR
    )


def test_last_use_counts_a_write_that_left_the_stamp_old(tmp_path):
    ext, projects, env = _checkout_family(tmp_path)
    checkout = projects / "alpha"
    checkout.mkdir()
    roots = _checkout_state(ext, checkout)
    checkout_state.stamp_checkout_state(checkout, env)
    target = roots["cargo-target"]
    now = time.time()
    _last_used([target], 40 * DAY, now)
    # A build wrote the target without stamping it.
    fresh = target / "debug"
    fresh.mkdir()
    os.utime(target, (now - 40 * DAY, now - 40 * DAY))
    os.utime(fresh, (now - HOUR, now - HOUR))
    assert checkout_state.checkout_state_last_use(target) == pytest.approx(now - HOUR)
    assert str(target.resolve()) not in _reclaimed(_gc(ext, env, now))


def test_a_use_rewrites_the_stamp_at_most_once_per_resolution(tmp_path):
    root = tmp_path / "artifacts" / "target" / "checkouts" / "alpha-0123456789ab"
    checkout_state.record_checkout_state_use(root, now=1_000.0)
    assert not root.exists(), "recording a use never creates a root"
    root.mkdir(parents=True)
    stamp = root / checkout_state.LAST_USE_STAMP
    checkout_state.record_checkout_state_use(root, now=1_000_000.0)
    assert stamp.stat().st_mtime == 1_000_000.0
    checkout_state.record_checkout_state_use(root, now=1_000_000.0 + 0.5 * HOUR)
    assert stamp.stat().st_mtime == 1_000_000.0
    checkout_state.record_checkout_state_use(root, now=1_000_000.0 + 1.5 * HOUR)
    assert stamp.stat().st_mtime == 1_000_000.0 + 1.5 * HOUR
    session = root / "sessions" / "shard-7"
    session.mkdir(parents=True)
    stamp.unlink()
    checkout_state.record_checkout_target_use(session, checkout=tmp_path / "x")
    assert (session / checkout_state.LAST_USE_STAMP).is_file(), "the session"
    # The root's name is not checkout x's component: x's use records and
    # binds nothing (only the owner's use creates the artifact record).
    from molt import artifact_index

    assert (
        artifact_index.read_records(artifact_index.index_for(tmp_path / "artifacts"))
        == ()
    )
    assert not (root / checkout_state.OWNER_RECORD).exists()


def _forge(record: Path, **changes) -> None:
    payload = json.loads(record.read_text(encoding="utf-8"))
    payload.update(changes)
    record.write_text(json.dumps(payload), encoding="utf-8")


@pytest.mark.parametrize(
    "case",
    [
        "component",
        "kind",
        "relative",
        "extra-key",
        "owner-present",
        "owner-volume-missing",
        "foreign-record",
    ],
)
def test_a_root_without_exact_owner_proof_waits_for_the_max_age(tmp_path, case):
    ext, projects, env = _checkout_family(tmp_path)
    gone = projects / "gone"
    gone.mkdir()
    roots = _checkout_state(ext, gone)
    checkout_state.stamp_checkout_state(gone, env)
    # A pytest cache and a Cargo target are both named by the component, so
    # only the kind binding refuses a record of the other kind. A Cargo
    # target's owner is its artifact record's lease, never this record.
    target = roots["pytest-cache"]
    record = target / checkout_state.OWNER_RECORD
    if case == "component":
        # A real, absent checkout whose component is not this root's name.
        _forge(record, owner=str(projects / "elsewhere"))
    elif case == "kind":
        _forge(record, kind="cargo-target")
    elif case == "relative":
        _forge(record, owner="projects/gone")
    elif case == "extra-key":
        _forge(record, note="x")
    elif case == "foreign-record":
        # A valid record copied from another checkout's target.
        other = projects / "other"
        other.mkdir()
        other_roots = _checkout_state(ext, other)
        checkout_state.stamp_checkout_state(other, env)
        record.write_bytes(
            (other_roots["pytest-cache"] / checkout_state.OWNER_RECORD).read_bytes()
        )
        other.rmdir()
    if case != "owner-present":
        gone.rmdir()
    if case == "owner-volume-missing":
        # The owner's parent is gone too, as for an unmounted volume.
        unmounted = tmp_path / "volume" / "gone"
        _forge(record, owner=str(unmounted))
        moved = target.parent / dx.checkout_component(unmounted)
        target.rename(moved)
        target = moved
    now = time.time()
    _last_used([target], 3 * HOUR, now)
    assert str(target.resolve()) not in _reclaimed(_gc(ext, env, now))
    assert target.is_dir()
    _last_used([target], 31 * DAY, now)
    assert str(target.resolve()) in _reclaimed(_gc(ext, env, now))


def test_foreign_and_symlinked_entries_are_never_checkout_state(tmp_path):
    ext, projects, env = _checkout_family(tmp_path)
    gone = projects / "gone"
    gone.mkdir()
    elsewhere = tmp_path / "elsewhere"
    roots = _checkout_state(elsewhere, gone)
    checkout_state.stamp_checkout_state(gone, {"MOLT_EXT_ROOT": str(elsewhere)})
    gone.rmdir()
    containers = ext / "target" / "checkouts"
    containers.mkdir(parents=True)
    link = containers / dx.checkout_component(gone)
    link.symlink_to(roots["cargo-target"], target_is_directory=True)
    foreign = [
        containers / "notes",
        ext / "uv-project-envs" / "my-env",
        containers / "x",
    ]
    for path in foreign:
        path.mkdir(parents=True)
    now = time.time()
    _last_used([roots["cargo-target"], *foreign], 60 * DAY, now)
    for path in foreign:
        assert dg._is_reclaimable(path, ext) is None
    assert _gc(ext, env, now).reclaimed == []
    assert (roots["cargo-target"] / "payload.bin").is_file()
    assert all(path.is_dir() for path in foreign)


def test_quarantined_incremental_state_of_every_cargo_target_retires(tmp_path):
    """A build quarantines interrupted incremental state beside the target it
    built. Checkout targets live below target/checkouts, and the guard looked
    only in target/ and its children: on 2026-11-07 the integrator host held
    129.7 GB of quarantines that no collection could see."""
    from tools.memory_guard_core.cargo_quarantine import cargo_quarantine_parent

    ext, projects, env = _checkout_family(tmp_path)
    checkout = projects / "alpha"
    checkout.mkdir()
    target = _checkout_state(ext, checkout)["cargo-target"]
    checkout_state.stamp_checkout_state(checkout, env)
    session = target / "sessions" / "proof-rust"
    session.mkdir(parents=True)
    now = time.time()
    old = 3 * DAY
    owners = (ext / "target", target, session)
    stale = [
        cargo_quarantine_parent(owner) / "20261104-234329-pid77144-signal_exit-ad6b"
        for owner in owners
    ]
    for quarantine in stale:
        _make_dir(quarantine, size_bytes=_GB, age_s=old, now=now)
    fresh = cargo_quarantine_parent(target) / "20261107-010101-pid1-signal_exit-fresh"
    _make_dir(fresh, size_bytes=_GB, age_s=30 * 60, now=now)
    live = target / "debug" / "deps"
    _make_dir(live, size_bytes=_GB, age_s=60, now=now)

    targets = dg._cargo_target_roots(ext.resolve())
    assert {p.resolve() for p in dg._iter_quarantine_dirs(targets)} == {
        p.resolve() for p in (*stale, fresh)
    }
    reclaimed = _reclaimed(_gc(ext, env, now))
    assert _resolved(stale) <= reclaimed
    assert not any(quarantine.exists() for quarantine in stale)
    # Idle less than the session limit, and the checkout's own live payload.
    assert (fresh / "artifact.bin").is_file()
    assert (live / "artifact.bin").is_file()


def test_stale_toolchain_partitions_retire_and_the_newest_stays(tmp_path: Path) -> None:
    """HF-942: a toolchain or resource change starts a new partition in the
    target, and nothing retired the old ones (slot-07: 9, 22.9 GiB)."""
    ext, projects, env = _checkout_family(tmp_path)
    checkout = projects / "alpha"
    checkout.mkdir()
    target = _checkout_state(ext, checkout)["cargo-target"]
    checkout_state.stamp_checkout_state(checkout, env)
    now = time.time()
    partitions = target / ".molt-toolchains"
    old = partitions / ("a" * 64)
    recent = partitions / ("b" * 64)
    newest = partitions / ("c" * 64)
    _make_dir(old, size_bytes=_GB, age_s=8 * DAY, now=now)
    _make_dir(recent, size_bytes=_GB, age_s=2 * DAY, now=now)
    _make_dir(newest, size_bytes=_GB, age_s=60, now=now)
    # Written by the previous compiler identity half an hour ago (HF-1047);
    # only the guard's own rail (reclaim_min_idle) is younger.
    previous = partitions / ("e" * 64)
    _make_dir(previous, size_bytes=_GB, age_s=30 * 60, now=now)
    not_a_partition = partitions / "notes"
    _make_dir(not_a_partition, size_bytes=_GB, age_s=30 * DAY, now=now)

    assert dg._is_reclaimable(old, ext) == "toolchain-partition"
    assert dg._is_reclaimable(not_a_partition, ext) is None
    assert set(dg.stale_toolchain_partitions(target, now=now)) == {old}
    reclaimed = _reclaimed(_gc(ext, env, now))
    assert old.resolve() in {Path(path) for path in reclaimed}
    assert not old.exists()
    for kept in (recent, previous, newest, not_a_partition):
        assert kept.is_dir()
    # A live build of the same checkout (its guard names the target) keeps
    # no old partition; a guard whose own coordinate lies in a partition
    # keeps that one (HF-1047).
    markers = ext / "tmp/memory_guard/active"
    markers.mkdir(parents=True)
    _guard_marker(
        markers,
        8181,
        "spawn_pending",
        artifact_scope={"checkout": str(checkout), "paths": [str(target)]},
    )
    _guard_marker(
        markers,
        8282,
        "spawn_pending",
        artifact_scope={"checkout": str(checkout), "paths": [str(recent / "debug")]},
    )
    pressured = dg.gc(
        root=ext,
        env=env,
        now_fn=lambda: now,
        log=False,
        free_space_low=lambda volume: volume == ext.resolve(),
    )
    # A measured shortfall retires every unlocked partition but the newest,
    # however recently used.
    assert str(previous.resolve()) in _reclaimed(pressured)
    assert not previous.exists()
    assert recent.is_dir()
    assert newest.is_dir() and not_a_partition.is_dir()
    # The target's own owner and use metadata survive its partition's removal.
    assert dg.checkout_state_kind_of(target, ext) == "cargo-target"


def test_a_measured_shortfall_retires_old_partitions_under_a_live_build(
    tmp_path: Path,
) -> None:
    """HF-1047: the shortfall path (ensure_free) saw no toolchain partition,
    so a refused gate kept 24 GB of partitions idle 11 hours in its target.
    A live build's guard keeps only the partition its coordinate lies in."""
    ext, projects, env = _checkout_family(tmp_path)
    checkout = projects / "alpha"
    checkout.mkdir()
    target = _checkout_state(ext, checkout)["cargo-target"]
    checkout_state.stamp_checkout_state(checkout, env)
    now = time.time()
    partitions = target / ".molt-toolchains"
    previous = partitions / ("a" * 64)
    in_use = partitions / ("b" * 64)
    newest = partitions / ("c" * 64)
    _make_dir(previous, size_bytes=_GB, age_s=11 * HOUR, now=now)
    _make_dir(in_use, size_bytes=_GB, age_s=11 * HOUR, now=now)
    _make_dir(newest, size_bytes=_GB, age_s=60, now=now)
    markers = ext / "tmp/memory_guard/active"
    markers.mkdir(parents=True)
    # The gate's own build names the target; another names a partition.
    _guard_marker(
        markers,
        8181,
        "spawn_pending",
        artifact_scope={"checkout": str(checkout), "paths": [str(target)]},
    )
    _guard_marker(
        markers,
        8282,
        "spawn_pending",
        artifact_scope={"checkout": str(checkout), "paths": [str(in_use / "debug")]},
    )
    result = dg.ensure_free(
        root=ext,
        env=env,
        config=_cfg(),
        now_fn=lambda: now,
        free_bytes_fn=lambda: 0,
        log=False,
    )
    reclaimed = {item["path"] for item in result.reclaimed}
    assert str(previous) in reclaimed or str(previous.resolve()) in reclaimed
    assert not previous.exists()
    assert in_use.is_dir() and newest.is_dir()
    assert target.is_dir()


def test_a_lone_old_partition_is_its_targets_newest_and_stays(tmp_path: Path) -> None:
    target = tmp_path / "target"
    lone = target / ".molt-toolchains" / ("d" * 64)
    lone.mkdir(parents=True)
    old = time.time() - 30 * DAY
    os.utime(lone, (old, old))
    assert not dg.stale_toolchain_partitions(target, now=time.time())


def test_daily_pressure_uses_hot_free_space_and_keeps_cross_volume_custody(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from molt import default_paths
    from molt.memory_guard_paths import active_guard_marker_dirs_of

    monkeypatch.setattr(default_paths, "_HOT_STATES", {})
    artifact = tmp_path / "artifact"
    artifact.mkdir()
    hot = tmp_path / "home" / "hot"
    hot.mkdir(parents=True)
    (artifact / default_paths.HOT_STATE_RECORD).write_text(
        json.dumps(
            {
                "schema": default_paths.HOT_STATE_SCHEMA,
                "root": str(hot),
                "budget_bytes": 1 << 30,
            }
        ),
        encoding="utf-8",
    )
    idle = hot / "target" / "lane-idle"
    held = hot / "target" / "lane-held"
    unrelated = artifact / "target" / "lane-other-volume"
    now = time.time()
    for target in (idle, held):
        _make_cargo_target(target, size_bytes=64, age_s=3 * HOUR, now=now)
    _make_cargo_target(unrelated, size_bytes=64, age_s=4 * HOUR, now=now)

    markers = active_guard_marker_dirs_of(artifact)[0]
    markers.mkdir(parents=True, exist_ok=True)
    _guard_marker(
        markers,
        8282,
        "spawn_pending",
        artifact_scope={"checkout": str(artifact), "paths": [str(held)]},
    )

    def device(path: Path) -> int | None:
        if not path.exists():
            return None
        return 2 if path.is_relative_to(hot) else 1

    def free(path: Path) -> Callable[[], int]:
        if path == hot:
            return lambda: (32 if idle.exists() else 52) * _GB
        return lambda: 100 * _GB

    monkeypatch.setattr(dg, "_device_of", device)
    monkeypatch.setattr(dg, "_default_free_fn", free)

    def forbidden_inventory(_root: Path) -> Iterator[Path]:
        yield pytest.fail("no legacy image needs a cross-volume checkout inventory")

    monkeypatch.setattr(dg, "_live_checkouts", forbidden_inventory)
    hot_pressure, _, _, artifact_pressure = dg.collect(root=artifact, env={})

    assert hot_pressure.root == str(hot)
    assert set(hot_pressure.scope_roots) == {str(artifact), str(hot)}
    assert _reclaimed(hot_pressure) == {str(idle)}
    assert (hot_pressure.free_before, hot_pressure.free_after) == (32 * _GB, 52 * _GB)
    assert not artifact_pressure.triggered
    assert held.is_dir() and unrelated.is_dir()


def test_live_use_keeps_checkout_state_from_every_reclaim(tmp_path):
    ext, projects, env = _checkout_family(tmp_path)
    gone = projects / "gone"
    gone.mkdir()
    roots = _checkout_state(ext, gone)
    checkout_state.stamp_checkout_state(gone, env)
    gone.rmdir()
    target = roots["cargo-target"]
    now = time.time()
    _last_used(roots.values(), 60 * DAY, now)
    protected = {**env, "CARGO_TARGET_DIR": str(target)}
    assert str(target.resolve()) not in _reclaimed(_gc(ext, protected, now))
    retired = dg.reclaim_checkout_state(gone, root=ext, env=protected)
    assert {row["path"]: row["reason"] for row in retired.skipped} == {
        str(target.resolve()): "protected"
    }
    if os.name == "nt":
        return
    import fcntl

    other = projects / "other"
    other.mkdir()
    other_roots = _checkout_state(ext, other)
    checkout_state.stamp_checkout_state(other, env)
    other.rmdir()
    locked = other_roots["cargo-target"]
    _last_used(other_roots.values(), 60 * DAY, now)
    with open(locked / ".cargo-lock", "a+b") as handle:
        fcntl.flock(handle.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
        os.utime(locked / ".cargo-lock", (now - 60 * DAY, now - 60 * DAY))
        assert str(locked.resolve()) not in _reclaimed(_gc(ext, env, now))
        retired = dg.reclaim_checkout_state(other, root=ext, env=env)
        assert {row["path"]: row["reason"] for row in retired.skipped} == {
            str(locked.resolve()): "lock-held"
        }


def test_pressure_evicts_checkout_state_by_last_use_outside_the_window(tmp_path):
    ext, projects, env = _checkout_family(tmp_path)
    ages = {"oldest": 20 * DAY, "older": 10 * DAY, "recent": 1 * HOUR}
    roots = {}
    for name, age in ages.items():
        checkout = projects / name
        checkout.mkdir()
        # Never stamped, so unleased: only a shortfall's LRU retires these.
        roots[name] = _checkout_state(ext, checkout)["cargo-target"]
    leased = projects / "leased"
    leased.mkdir()
    leased_target = _checkout_state(ext, leased)["cargo-target"]
    checkout_state.stamp_checkout_state(leased, env)
    now = time.time()
    _last_used([leased_target], 30 * DAY, now)
    for name, age in ages.items():
        _last_used([roots[name]], age, now)
    # The capacity feed reports enough headroom after the oldest retirement.
    volume = _SimulatedVolume(
        start_free=1 * _GB, sized={roots["oldest"]: 50 * _GB, roots["older"]: 50 * _GB}
    )
    result = dg.ensure_free(
        root=ext, config=_cfg(), env=env, free_bytes_fn=volume, now_fn=lambda: now
    )
    assert _reclaimed(result) == {str(roots["oldest"].resolve())}
    assert roots["older"].is_dir() and roots["recent"].is_dir()
    volume.start_free = -100 * _GB
    again = dg.ensure_free(
        root=ext, config=_cfg(), env=env, free_bytes_fn=volume, now_fn=lambda: now
    )
    assert _reclaimed(again) == {str(roots["older"].resolve())}
    assert roots["recent"].is_dir(), "a root used within the window survives pressure"
    assert leased_target.is_dir(), "a live lease is never retired"


def test_retirement_reclaims_only_its_checkouts_state_at_once(tmp_path, monkeypatch):
    from molt import artifact_index, build_state_layout
    from molt.memory_guard_paths import active_guard_marker_dirs_of

    ext, projects, env = _checkout_family(tmp_path)
    retired, earlier = projects / "retired", projects / "earlier"
    retired.mkdir()
    earlier.mkdir()
    retired_roots = _checkout_state(ext, retired)
    earlier_roots = _checkout_state(ext, earlier)
    checkout_state.stamp_checkout_state(retired, env)
    checkout_state.stamp_checkout_state(earlier, env)
    _last_used(earlier_roots.values(), 3 * HOUR, time.time())
    # A matching owner is only a selection hint: a copied record under the
    # wrong target hash must not grant deletion authority.
    control = retired_roots["build-control"]
    wrong_name = ("0" if control.name[0] != "0" else "1") + control.name[1:]
    forged = control.with_name(wrong_name)
    forged.mkdir()
    (forged / checkout_state.OWNER_RECORD).write_bytes(
        (control / checkout_state.OWNER_RECORD).read_bytes()
    )
    resolve_owned_path = build_state_layout.resolve_owned_path
    resolved_owners = []

    def resolve_selected_owner(path):
        assert path != earlier_roots["cargo-target"], (
            "retirement resolved an unrelated target before selecting its owner"
        )
        resolved_owners.append(path)
        return resolve_owned_path(path)

    monkeypatch.setattr(
        build_state_layout, "resolve_owned_path", resolve_selected_owner
    )
    retired.rmdir()
    earlier.rmdir()
    index = artifact_index.index_for(ext)
    assert index is not None
    interrupted = index.tombstones / "interrupted"
    interrupted.mkdir(parents=True)
    (interrupted / "payload").write_bytes(b"preserved")
    ghost = artifact_index.record_artifact(
        ext / "target" / "ghost", root=ext, lease=None, used_at=1.0
    )
    assert ghost is not None
    env["MOLT_SESSION_ID"] = "unrelated"

    def unrelated(*args: object, **kwargs: object) -> None:
        pytest.fail("explicit retirement entered global discovery or maintenance")

    for name in (
        "_scan_records",
        "_unrecorded_targets",
        "_sweep_tombstones",
        "_retire_dead_test_artifacts",
    ):
        monkeypatch.setattr(artifact_index, name, unrelated)
    monkeypatch.setattr(dg, "_checkout_state_dirs", unrelated)
    monkeypatch.setattr(dg, "session_target_dirs", unrelated)
    # A guard elsewhere in the artifact root says nothing about these roots.
    markers = active_guard_marker_dirs_of(ext)[0]
    markers.mkdir(parents=True)
    _guard_marker(markers, 4242, "child_running")

    dry = dg.reclaim_checkout_state(retired, root=ext, env=env, apply=False)
    assert len(dry.reclaimed) == len(retired_roots) and all(
        p.is_dir() for p in retired_roots.values()
    )
    result = dg.reclaim_checkout_state(retired, root=ext, env=env)
    assert _reclaimed(result) == _resolved(retired_roots.values())
    assert not any(path.exists() for path in retired_roots.values())
    # Only a separate maintenance pass may touch these, even after the window.
    assert (interrupted / "payload").read_bytes() == b"preserved"
    assert index.record_path(ghost.key).is_file()
    assert all(path.is_dir() for path in earlier_roots.values())
    assert forged.is_dir(), "selection must not replace target-address binding"
    assert retired_roots["cargo-target"] in resolved_owners


@pytest.mark.parametrize(
    "boundary", ["before", "sizing", "target-during-sizing", "after-rename"]
)
def test_retirement_keeps_reused_checkout_or_cargo_coordinate(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, boundary: str
) -> None:
    from molt import artifact_index

    ext, projects, env = _checkout_family(tmp_path)
    checkout = projects / "reused"
    checkout.mkdir()
    roots = _checkout_state(ext, checkout)
    checkout_state.stamp_checkout_state(checkout, env)
    target = roots["cargo-target"]
    control = roots["build-control"]
    checkout.rmdir()
    size, remove = artifact_index.allocated_bytes, dg.delete_path

    def reuse_source(path: Path) -> int:
        count = size(path)
        if path == target:
            if boundary == "sizing":
                checkout.mkdir()
            else:
                target.rename(target.with_name("previous"))
                target.mkdir()
                (target / "next").write_bytes(b"next")
        return count

    def reuse_target(
        path: Path, *, owning_root: Path | None = None
    ) -> tuple[bool, str]:
        if path.parent.name == "tombstones":
            # A new writer can claim the target while the old tree is removed.
            target.mkdir()
            (target / "CACHEDIR.TAG").touch()
            checkout_state.record_checkout_target_use(target, checkout=checkout)
            (control / "next").write_bytes(b"next")
        return remove(path, owning_root=owning_root)

    if boundary == "before":
        checkout.mkdir()
    elif boundary in ("sizing", "target-during-sizing"):
        monkeypatch.setattr(artifact_index, "allocated_bytes", reuse_source)
    else:
        monkeypatch.setattr(dg, "delete_path", reuse_target)
    result = dg.reclaim_checkout_state(checkout, root=ext, env=env)
    assert not result.errors
    assert artifact_index.recorded_lease(target, ext) == checkout
    assert str(control) not in _reclaimed(result)
    if boundary == "target-during-sizing":
        assert str(target) not in _reclaimed(result)
        assert (target / "next").read_bytes() == b"next"
    elif boundary == "after-rename":
        assert str(target) in _reclaimed(result)
        assert (control / "next").read_bytes() == b"next"
    else:
        assert checkout.is_dir() and not result.reclaimed
        assert all(root.is_dir() for root in roots.values())


def test_retirement_rechecks_index_identity_and_split_build_locks(
    tmp_path: Path,
) -> None:
    from molt import artifact_index
    from molt.build_state_layout import build_state_address
    from molt.file_locks import _release_file_lock, _try_acquire_file_lock

    ext, projects, env = _checkout_family(tmp_path)
    checkout, live = projects / "retired", projects / "live"
    checkout.mkdir()
    live.mkdir()
    target = _checkout_state(ext, checkout)["cargo-target"]
    checkout_state.stamp_checkout_state(checkout, env)
    checkout.rmdir()
    other = tmp_path / "other"
    control = other.joinpath(
        *checkout_state.CHECKOUT_STATE_CONTAINERS["build-control"],
        build_state_address(target),
    )
    control.mkdir(parents=True)
    lock = _try_acquire_file_lock(control / "diff_run.lock")
    assert lock is not None
    try:
        report = artifact_index.collect_cargo_targets(
            (ext, other), mode=artifact_index.CollectMode.APPLY, retired_lease=checkout
        )
        assert [row.keep for row in report.decisions] == [
            artifact_index.KeepReason.BUILD_LOCK_HELD
        ]
    finally:
        _release_file_lock(lock)
    index = artifact_index.index_for(ext)
    assert index is not None
    (record,) = artifact_index.read_records(index)

    def replace_before_lock(_root: Path) -> int:
        if artifact_index.recorded_lease(target, ext) == checkout:
            index.record_path(record.key).unlink()
            artifact_index.record_artifact(target, root=ext, lease=live, used_at=1.0)
        return 0

    report = artifact_index.collect_cargo_targets(
        (ext,),
        mode=artifact_index.CollectMode.APPLY,
        retired_lease=checkout,
        measure_free=replace_before_lock,
    )
    assert len(report.decisions) == 1 and report.decisions[0].retire is None
    assert artifact_index.recorded_lease(target, ext) == live
    assert (target / "payload.bin").is_file()


def test_dx_completion_dispatches_idle_state_without_collecting_its_environment(
    tmp_path,
):
    from tests.process_guard_common import run_guarded_test_process

    ext, projects, env = _checkout_family(tmp_path)
    gone, user = projects / "gone", projects / "user"
    gone.mkdir()
    user.mkdir()
    gone_roots = _checkout_state(ext, gone)
    checkout_state.stamp_checkout_state(gone, env)
    gone.rmdir()
    now = time.time()
    _last_used(gone_roots.values(), 3 * HOUR, now)
    code = (
        "import sys; from pathlib import Path\n"
        f"sys.path[:0] = [{str(ROOT)!r}, {str(ROOT / 'src')!r}]\n"
        "from molt.dx import RunContext, collect_checkout_state_after_result\n"
        "from molt import dx; from tools import disk_guard; from types import SimpleNamespace\n"
        "def schedule(root, environment, *, cwd):\n"
        " assert root == Path(sys.argv[2]) and cwd == Path(sys.argv[1])\n"
        " disk_guard.collect_due(root=root, env=environment)\n"
        " return root / 'fixture-maintenance'\n"
        "dx._source_checkout_maintenance = lambda: SimpleNamespace(schedule=schedule)\n"
        "env = RunContext(Path(sys.argv[1]), session_prefix='t').canonical_env(\n"
        "    {'MOLT_EXT_ROOT': sys.argv[2], 'PATH': '/usr/bin:/bin'}, create_dirs=True)\n"
        "assert Path(sys.argv[3]).is_dir(), 'environment construction collected global state'\n"
        "collect_checkout_state_after_result(env, cwd=Path(sys.argv[1]))\n"
    )
    # A real source process, outside pytest's automatic-maintenance opt-out.
    clean = {
        key: value
        for key, value in os.environ.items()
        if not key.startswith(("PYTEST_", "MOLT_PYTEST_"))
    }

    def run() -> None:
        completed = run_guarded_test_process(
            [
                sys.executable,
                "-c",
                code,
                str(user),
                str(ext),
                str(next(iter(gone_roots.values()))),
            ],
            cwd=tmp_path,
            env=clean,
            timeout=120,
        )
        assert completed.returncode == 0, completed.stderr

    run()
    assert not any(path.exists() for path in gone_roots.values())
    assert ext.joinpath(*checkout_state.GC_STAMP).is_file()
    # The next idle orphan waits for tomorrow's collection.
    later = projects / "later"
    later.mkdir()
    later_roots = _checkout_state(ext, later)
    checkout_state.stamp_checkout_state(later, env)
    later.rmdir()
    _last_used(later_roots.values(), 3 * HOUR, now)
    # The environment-only assertion still names a real idle root on run two.
    gone_roots = later_roots
    run()
    assert all(path.is_dir() for path in later_roots.values())
    assert not checkout_state.checkout_state_gc_due(ext)
    assert checkout_state.checkout_state_gc_due(ext, now=now + 25 * HOUR)


@pytest.mark.parametrize(
    "extra",
    [
        {"MOLT_DISABLE_DISK_GUARD": "1"},
        {"PYTEST_CURRENT_TEST": "fixture"},
        {"MOLT_MEMORY_GUARD_ACTIVE": "1"},
        {"MOLT_MEMORY_GUARD_STARTUP_JSON": "pending-startup.json"},
    ],
)
def test_automatic_collection_requires_an_eligible_outer_completion(
    tmp_path, monkeypatch, extra
):
    ext, _projects, env = _checkout_family(tmp_path)

    def forbidden():
        pytest.fail("ineligible completion loaded the collector")

    monkeypatch.setattr(dx, "_source_checkout_maintenance", forbidden)
    dx.collect_checkout_state_after_result({**env, **extra}, cwd=tmp_path)
    assert not ext.joinpath(*checkout_state.GC_STAMP).exists()


@pytest.mark.parametrize("volume", ["hot", "artifact"])
def test_completion_wakes_only_due_raw_volume_pressure(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, volume: str
) -> None:
    """HF-1047: either Molt-owned volume below its floor wakes one reclaim."""
    from molt import default_paths, disk_capacity
    from tools import checkout_maintenance, controller_source, detached_execution

    artifact, _projects, env = _checkout_family(tmp_path)
    hot = tmp_path / "hot"
    hot.mkdir()
    (artifact / default_paths.HOT_STATE_RECORD).write_text(
        json.dumps(
            {
                "schema": default_paths.HOT_STATE_SCHEMA,
                "root": str(hot),
                "budget_bytes": 1,
            }
        ),
        encoding="utf-8",
    )
    daily = artifact.joinpath(*checkout_state.GC_STAMP)
    daily.parent.mkdir()
    daily.touch()
    last_daily = time.time() - HOUR
    os.utime(daily, (last_daily, last_daily))
    daily_identity = daily.stat().st_mtime_ns
    raw_free = 80 * _GB
    supported = False
    launches: list[Path] = []
    attempts: list[Path] = []
    pin = "1" * 40

    pressured = hot if volume == "hot" else artifact

    def measure(path: Path) -> int:
        assert path in (hot, artifact)
        return raw_free if path == pressured else 1 << 40

    def forbidden(*_args: object, **_kwargs: object) -> None:
        pytest.fail("pressure wakeup attempted build admission or full collection")

    def git_bytes(_repo: Path, command: str, *_args: str) -> bytes:
        if command == "rev-parse":
            return pin.encode()
        assert command == "cat-file"
        return Path(checkout_maintenance.__file__).read_bytes() if supported else b""

    @contextmanager
    def controller(
        _repo: Path, _common: Path, selected: str
    ) -> Iterator[controller_source.Controller]:
        assert supported and selected == pin
        yield controller_source.Controller(pin, ROOT)

    def reclaim(
        minimum: float,
        *,
        root: Path,
        volume_root: Path | None,
        env: Mapping[str, str],
        refusal_bytes: int | None,
    ) -> dg.ReclaimResult:
        # The pressure wakeup is not a refused admission.
        assert refusal_bytes is None
        if volume == "hot":
            assert minimum == default_paths.HOT_STATE_MIN_FREE_BYTES / _GB
            assert volume_root == hot
        else:
            # Pressure reclaims toward the target, above the build floor.
            assert minimum == disk_capacity.HOST_STORAGE.reclaim_target.bytes / _GB
            assert volume_root is None
        assert root == artifact
        assert env["MOLT_EXT_ROOT"] == str(artifact)
        attempts.append(pressured)
        return dg.ReclaimResult("pressure", str(pressured), True, raw_free, raw_free)

    def launch(
        state: Path,
        command: Sequence[str],
        *,
        cwd: Path,
        environment: Mapping[str, str],
        controller: controller_source.Controller,
    ) -> int:
        assert cwd == ROOT and controller.key == pin
        assert state.name == f"pressure-{daily_identity}"
        assert environment["MOLT_DIFF_CARGO_TARGET_DIR"] == str(
            artifact / "protected-target"
        )
        launches.append(state)
        return checkout_maintenance.main(list(command[-5:]))

    monkeypatch.setenv("MOLT_EXT_ROOT", str(artifact))
    # The maintenance child reads the process environment; an operator's
    # floor override must not decide this test.
    monkeypatch.delenv(disk_capacity.DISK_GUARD_HIGH_WATER_ENV, raising=False)
    monkeypatch.setattr(disk_capacity, "_default_measure_free_bytes", measure)
    monkeypatch.setattr(disk_capacity, "require_build_capacity", forbidden)
    monkeypatch.setattr(dg, "collect", forbidden)
    monkeypatch.setattr(dg, "ensure_free", reclaim)
    monkeypatch.setattr(controller_source, "_git_bytes", git_bytes)
    monkeypatch.setattr(controller_source, "controller_source", controller)
    monkeypatch.setattr(detached_execution, "launch_detached", launch)

    dx.collect_checkout_state_after_result(env, cwd=artifact)
    assert not launches
    raw_free = 18 * _GB
    dx.collect_checkout_state_after_result(env, cwd=artifact)
    assert (
        not launches and not artifact.joinpath(*checkout_state.PRESSURE_STAMP).exists()
    )

    supported = True
    protected_env = {**env, "MOLT_DIFF_CARGO_TARGET_DIR": "protected-target"}
    dx.collect_checkout_state_after_result(protected_env, cwd=artifact)
    assert len(launches) == 1 and attempts == [pressured]
    assert daily.stat().st_mtime_ns == daily_identity

    dx.collect_checkout_state_after_result(protected_env, cwd=artifact)
    assert len(launches) == 1 and attempts == [pressured]


def test_installed_completion_does_not_claim_source_collection(tmp_path, monkeypatch):
    ext, _projects, env = _checkout_family(tmp_path)
    monkeypatch.setattr(dx, "_source_checkout_maintenance", lambda: None)
    dx.collect_checkout_state_after_result(env, cwd=tmp_path)
    assert not ext.joinpath(*checkout_state.GC_STAMP).exists()


def test_installed_maintenance_selection_imports_no_source_tools(tmp_path, monkeypatch):
    installed = tmp_path / "installed"
    installed.mkdir()
    monkeypatch.setattr(dx, "compiler_source_root", lambda: installed)

    def forbidden(*_args, **_kwargs):
        pytest.fail("installed maintenance tried to resolve source artifact policy")

    monkeypatch.setattr(dx, "artifact_root", forbidden)
    assert dx.checkout_state_maintenance_environment(installed, {}) is None
    assert list(installed.iterdir()) == []


def test_maintenance_selection_failure_is_reported_without_replacing_result(
    tmp_path, monkeypatch, capsys
):
    def unavailable():
        raise RuntimeError("source unavailable")

    monkeypatch.setattr(dx, "compiler_source_root", unavailable)
    assert dx.checkout_state_maintenance_environment(tmp_path, {}) is None
    assert "checkout state GC failed: source unavailable" in capsys.readouterr().err


def test_due_collection_returns_real_reclaim_errors_and_throttles_failure(
    tmp_path, monkeypatch
):
    ext, projects, env = _checkout_family(tmp_path)
    gone = projects / "gone"
    gone.mkdir()
    roots = _checkout_state(ext, gone)
    checkout_state.stamp_checkout_state(gone, env)
    gone.rmdir()
    _last_used(roots.values(), 3 * HOUR, time.time())
    # This exercises retention errors, independently of the host's free space.
    monkeypatch.setattr(dg, "_default_free_fn", lambda _root: lambda: 40 * _GB)

    def refuse(*_args, **_kwargs):
        return False, "fixture-denied"

    monkeypatch.setattr(dg, "delete_path", refuse)
    results = dg.collect_due(root=ext, env=env)
    errors = [error for result in results for error in result.errors]
    assert errors and all(error.endswith(": fixture-denied") for error in errors)
    # The Cargo target leaves its coordinate as a tombstone before deletion,
    # so its build control is retired with it and fails the same way.
    assert {error.removesuffix(": fixture-denied") for error in errors} == _resolved(
        roots.values()
    )
    assert not roots["cargo-target"].exists()
    assert all(path.is_dir() for kind, path in roots.items() if kind != "cargo-target")
    assert not checkout_state.checkout_state_gc_due(ext)

    def forbidden(**_kwargs):
        pytest.fail("failed attempt was repeated before the next day")

    monkeypatch.setattr(dg, "collect", forbidden)
    assert dg.collect_due(root=ext, env=env) == []


def test_daily_collection_admission_is_nonblocking_across_processes(tmp_path):
    import subprocess
    from tests.process_guard_common import start_owned_test_process

    ext = tmp_path / "artifacts"
    ext.mkdir()
    code = (
        "import sys; from pathlib import Path\n"
        f"sys.path[:0] = [{str(ROOT)!r}, {str(ROOT / 'src')!r}]\n"
        "from molt.checkout_state import checkout_state_gc\n"
        "with checkout_state_gc(Path(sys.argv[1])) as admitted:\n"
        " print(admitted, flush=True)\n"
        " sys.stdin.read(1)\n"
    )
    with start_owned_test_process(
        [sys.executable, "-c", code, str(ext)],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    ) as child:
        assert child.stdout is not None and child.stdin is not None
        try:
            assert child.stdout.readline().strip() == "True"
            # Force the cadence due while another process still holds admission.
            # A stamp-only implementation would admit this second collector.
            stamp = ext.joinpath(*checkout_state.GC_STAMP)
            os.utime(stamp, (1, 1))
            with checkout_state.checkout_state_gc(ext) as admitted:
                assert admitted is False
            assert dg.collect_due(root=ext, env={}) == []
            assert child.poll() is None
        finally:
            child.communicate("x", timeout=10)
        assert child.returncode == 0
    assert not checkout_state.checkout_state_gc_due(ext)
    os.utime(ext.joinpath(*checkout_state.GC_STAMP), (1, 1))
    with pytest.raises(RuntimeError, match="interrupted fixture"):
        with checkout_state.checkout_state_gc(ext) as admitted:
            assert admitted is True
            raise RuntimeError("interrupted fixture")
    assert not checkout_state.checkout_state_gc_due(ext)
    os.utime(ext.joinpath(*checkout_state.GC_STAMP), (1, 1))
    with checkout_state.checkout_state_gc(ext) as admitted:
        assert admitted is True


@pytest.mark.parametrize("owner", ["memory_guard", "dx_run", "nested_guarded_exec"])
def test_outer_completion_publishes_payload_before_maintenance_dispatch(
    tmp_path, monkeypatch, owner
):
    import argparse
    from tools import memory_guard
    from molt.cli import dx_cli
    from tests.process_guard_common import ModuleView

    ext, projects, env = _checkout_family(tmp_path)
    gone = projects / "gone"
    gone.mkdir()
    roots = _checkout_state(ext, gone)
    checkout_state.stamp_checkout_state(gone, env)
    gone.rmdir()
    _last_used(roots.values(), 3 * HOUR, time.time())
    marker = tmp_path / "payload-ran"
    summary = tmp_path / "guard.json"
    selected = {
        # `molt dx run` materializes this checkout's roots. A hosted job's
        # checkout contract is process-global; without it the checkout reads as
        # a plain clone whose custody is its own source tree.
        **{
            key: os.environ[key]
            for key in dx.GITHUB_ACTIONS_CUSTODY_ENV_KEYS
            if owner == "dx_run" and key in os.environ
        },
        **env,
        "PATH": os.environ.get("PATH", ""),
        "MOLT_DISK_GUARD_HIGH_WATER_GB": "0.001",
        "PYTHONDONTWRITEBYTECODE": "1",
    }
    command = [
        sys.executable,
        "-c",
        f"from pathlib import Path; Path({str(marker)!r}).write_text('closed payload', encoding='utf-8'); raise SystemExit(7)",
    ]
    if owner == "nested_guarded_exec":
        # The real outer guard supplies ACTIVE to the standalone nested
        # facade. Its payload environment drops internal keys, but its owner
        # eligibility must still defer to the outer guard's later terminal.
        command = [
            sys.executable,
            "-c",
            (
                "import sys; from pathlib import Path\n"
                f"sys.path[:0] = [{str(ROOT)!r}, {str(ROOT / 'src')!r}]\n"
                "from tools import guarded_exec\n"
                f"rc = guarded_exec.main(['--', *{command!r}])\n"
                f"assert all(Path(p).is_dir() for p in {[str(p) for p in roots.values()]!r}), 'nested facade collected inside outer guard'\n"
                "raise SystemExit(rc)\n"
            ),
        ]
    from types import SimpleNamespace

    observations = []

    def schedule(root, environment, *, cwd):
        assert marker.read_text(encoding="utf-8") == "closed payload"
        if owner != "dx_run":
            payload = json.loads(summary.read_text(encoding="utf-8"))
            assert payload["returncode"] == 7
            assert payload["descendants_closed"] is True
        observations.append(owner)
        assert root == ext
        assert environment["MOLT_EXT_ROOT"] == str(ext)
        dg.collect_due(root=root, env=environment)
        return ext / "fixture-maintenance"

    monkeypatch.setattr(
        dx, "_source_checkout_maintenance", lambda: SimpleNamespace(schedule=schedule)
    )
    if owner != "dx_run":
        result = memory_guard.main(
            [
                "--max-rss-gb",
                "1",
                "--max-total-rss-gb",
                "1",
                "--poll-interval",
                "0.01",
                "--summary-json",
                str(summary),
                "--",
                *command,
            ],
            environ=selected,
        )
    else:
        # DX selects the toolchain root independently of the artifact root.
        selected["MOLT_TARGET_ROOT"] = str(ext / "target-root")
        monkeypatch.setattr(dx_cli, "os", ModuleView(os, environ=selected))
        result = dx_cli._handle_run(argparse.Namespace(child_command=command))
    assert result == 7
    assert observations == [owner]
    assert not any(path.exists() for path in roots.values())


@pytest.mark.parametrize(
    "owner",
    [
        "build",
        "driver-fix",
        "cli-run",
        "cli-compare",
        "cli-test",
        "cli-diff",
        "cli-bench",
        "cli-profile",
        "cli-lint",
        "cli-harness",
        "cli-deploy",
    ],
)
def test_published_nonzero_result_dispatches_selected_root_alongside_live_use(
    tmp_path, monkeypatch, capsys, owner
):
    from molt.cli import build_command, build_output_layout
    from molt.cli.build_request import BuildRequest
    from molt.process_environment import ProcessEnvironment
    from tests.process_guard_common import ModuleView, run_guarded_test_process
    from tools import molt_dev
    from tools.molt_dev_policy import GateEnvironment

    ext, projects, selected = _checkout_family(tmp_path)
    live, gone = projects / "live", projects / "gone"
    live.mkdir()
    gone.mkdir()
    live_roots = _checkout_state(ext, live)
    gone_roots = _checkout_state(ext, gone)
    checkout_state.stamp_checkout_state(live, selected)
    checkout_state.stamp_checkout_state(gone, selected)
    selected = ProcessEnvironment(
        {
            **selected,
            "PATH": os.defpath,
            "MOLT_MEMORY_GUARD_STATE_ROOT": str(tmp_path / "guards"),
            "PYTHONDONTWRITEBYTECODE": "1",
        }
    )
    ambient = tmp_path / "ambient-artifacts"
    ambient.mkdir()
    valuable = ambient / "keep.bin"
    valuable.write_bytes(b"ambient is not the selected root")
    monkeypatch.setenv("MOLT_EXT_ROOT", str(ambient))
    marker = tmp_path / "payload-result"
    from types import SimpleNamespace

    observations = []

    def schedule(root, environment, *, cwd):
        assert marker.read_text(encoding="utf-8") == "7"
        assert "published result 7" in capsys.readouterr().out
        assert root == ext
        assert environment["MOLT_EXT_ROOT"] == str(ext)
        observations.append("publication precedes maintenance")
        dg.collect_due(root=root, env=environment)
        return ext / "fixture-maintenance"

    monkeypatch.setattr(
        dx, "_source_checkout_maintenance", lambda: SimpleNamespace(schedule=schedule)
    )

    def payload():
        proc = run_guarded_test_process(
            [
                sys.executable,
                "-c",
                (
                    f"from pathlib import Path; Path({str(marker)!r}).write_text('7', encoding='utf-8'); "
                    "raise SystemExit(7)"
                ),
            ],
            env=selected,
            check=False,
        )
        assert proc.returncode == 7
        print("published result 7")
        return 7

    if owner == "build":
        monkeypatch.setattr(build_output_layout, "os", ModuleView(os, environ=selected))
        command = build_command._in_build_scope(lambda _request: payload())

        def run():
            return command(BuildRequest(file_path="app.py", cache=False))

        expected = 7
    elif owner == "driver-fix":
        context = GateEnvironment(selected, None, False)
        monkeypatch.setattr(
            molt_dev, "prepare_gate_environment", lambda *_a, **_k: context
        )
        monkeypatch.setattr(molt_dev, "run_gate", lambda *_a, **_k: payload())
        (projects / "tools").mkdir(exist_ok=True)
        (projects / "tools" / "proof_plan.toml").write_text(
            'repair = ["python tools/encoding_gate.py --fix"]\n', encoding="utf-8"
        )
        args = molt_dev.build_parser().parse_args(["fix", "--repo", str(projects)])

        def run():
            return molt_dev.cmd_fix(args)

        expected = 1
    else:
        from molt.cli import entrypoint, entrypoint_dispatch

        args = SimpleNamespace(command=owner.removeprefix("cli-"), json=True)
        monkeypatch.setattr(entrypoint, "os", ModuleView(os, environ=selected))
        monkeypatch.setattr(
            entrypoint,
            "_build_entrypoint_parser",
            lambda: SimpleNamespace(parse_args=lambda: args),
        )
        monkeypatch.setattr(
            entrypoint_dispatch,
            "_dispatch_entrypoint_command",
            lambda *_a, **_kw: payload(),
        )
        run = entrypoint.main
        expected = 7
    chosen = live_roots["cargo-target"]
    bound = checkout_state.bound_checkout_owner(chosen, ext)
    with checkout_state.checkout_state_use(((chosen, bound),)):
        live.rmdir()
        gone.rmdir()
        _last_used([*live_roots.values(), *gone_roots.values()], 40 * DAY, time.time())
        before = (chosen / "payload.bin").read_bytes()
        assert run() == expected
        assert chosen.is_dir()
        assert (chosen / "payload.bin").read_bytes() == before
        assert not any(path.exists() for path in gone_roots.values())
    assert observations == ["publication precedes maintenance"]
    assert valuable.read_bytes() == b"ambient is not the selected root"


@pytest.mark.parametrize(
    "owner", ["build-json", "build-human", "difftest", "queue", "cli-harness"]
)
def test_terminal_output_reaches_real_pipe_before_blocked_maintenance(tmp_path, owner):
    import queue
    import subprocess
    import threading
    from tests.process_guard_common import (
        close_owned_test_process,
        start_owned_test_process,
    )

    entered = tmp_path / "maintenance-entered"
    program = tmp_path / "app.py"
    program.write_text("print('ok')\n", encoding="utf-8")
    source = f"""
import json, sys
from pathlib import Path
from types import SimpleNamespace
sys.path[:0] = [{str(ROOT)!r}, {str(ROOT / "src")!r}]
from molt import dx
assert not sys.stdout.line_buffering, "the oracle needs a buffered real pipe"
def block(env, *, cwd):
    Path({str(entered)!r}).write_text("entered", encoding="utf-8")
    assert sys.stdin.buffer.read(1) == b"r"
dx.collect_checkout_state_after_result = block
if {owner!r}.startswith("build-"):
    from molt.cli import build_command, output
    from molt.cli.build_request import BuildRequest
    def body(request):
        if {owner!r} == "build-json":
            output.emit_json({{"returncode": 7}}, True)
        else:
            output.success("human result 7")
        return 7
    rc = build_command._in_build_scope(body)(BuildRequest(file_path={str(program)!r}, cache=False))
elif {owner!r} == "cli-harness":
    from molt.cli import entrypoint, entrypoint_dispatch
    args = SimpleNamespace(command="harness", json=True)
    entrypoint._build_entrypoint_parser = lambda: SimpleNamespace(parse_args=lambda: args)
    def dispatch(*args, **kwargs):
        print(json.dumps({{"returncode": 7}}))
        return 7
    entrypoint_dispatch._dispatch_entrypoint_command = dispatch
    rc = entrypoint.main()
elif {owner!r} == "queue":
    from tools.proof_queue_pkg import runner
    runner._publish_terminal_result("failed", "fixture", 7, 1.0, Path("fixture.log"))
    block({{}}, cwd=Path.cwd())
    rc = 7
else:
    import subprocess
    from tools import molt_dev
    # The oracle is a child process writing to the inherited pipe.
    def oracle(command, *, repo, env):
        return subprocess.run([sys.executable, "-c", "print('{{\\"passed\\": true}}')"]).returncode
    molt_dev._run_live_gate = oracle
    args = molt_dev.build_parser().parse_args(["difftest", {str(program)!r}, "--root", {str(ROOT)!r}, "--target", "native", "--python-version", "3.12", "--json"])
    rc = molt_dev.cmd_difftest(args)
raise SystemExit(rc)
"""
    env = {
        key: value
        for key, value in os.environ.items()
        if key.upper()
        not in {
            "PYTHONUNBUFFERED",
            "PYTEST_CURRENT_TEST",
            "PYTEST_VERSION",
            "MOLT_MEMORY_GUARD_ACTIVE",
            "MOLT_MEMORY_GUARD_STARTUP_JSON",
            "MOLT_PROOF_QUEUE",
            "MOLT_PYTEST_OUTER_GUARD_REEXEC",
        }
    }
    env.update(
        {
            "MOLT_EXT_ROOT": str(tmp_path / "artifacts"),
            "MOLT_MEMORY_GUARD_STATE_ROOT": str(tmp_path / "guards"),
            "PYTHONDONTWRITEBYTECODE": "1",
        }
    )
    proc = start_owned_test_process(
        [sys.executable, "-c", source],
        env=env,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    observed = queue.Queue()
    reader = threading.Thread(
        target=lambda: observed.put(proc.stdout.readline()), daemon=True
    )
    reader.start()
    try:
        deadline = time.monotonic() + 5
        while (
            not entered.exists() and proc.poll() is None and time.monotonic() < deadline
        ):
            time.sleep(0.01)
        assert entered.exists(), "the command did not reach maintenance"
        try:
            line = observed.get(timeout=3)
        except queue.Empty:
            pytest.fail("terminal output stayed buffered while maintenance blocked")
        if owner == "build-human":
            assert line == b"human result 7\n"
        elif owner == "queue":
            assert line == b"failed fixture rc=7 elapsed=1.0s\n"
        else:
            payload = json.loads(line)
            assert (
                payload == {"returncode": 7}
                if owner != "difftest"
                else payload["passed"] is True
            )
        assert proc.poll() is None, (
            "publication must be visible before maintenance returns"
        )
    finally:
        try:
            proc.stdin.write(b"r")
            proc.stdin.flush()
        except BrokenPipeError:
            pass
        try:
            proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            close_owned_test_process(proc)
        reader.join(timeout=2)
        proc.stdin.close()
        proc.stdout.close()
        diagnostic = proc.stderr.read().decode("utf-8", "replace")
        proc.stderr.close()
    assert proc.returncode == (0 if owner == "difftest" else 7), diagnostic


def test_the_daily_collection_also_relieves_disk_pressure(tmp_path, monkeypatch):
    from molt.disk_capacity import DISK_GUARD_HIGH_WATER_ENV, DISK_GUARD_TARGET_ENV

    ext, projects, env = _checkout_family(tmp_path)
    idle, fresh = projects / "idle", projects / "fresh"
    idle.mkdir()
    fresh.mkdir()
    idle_roots = _checkout_state(ext, idle)
    fresh_roots = _checkout_state(ext, fresh)
    checkout_state.stamp_checkout_state(idle, env)
    checkout_state.stamp_checkout_state(fresh, env)
    now = time.time()
    _last_used(idle_roots.values(), 3 * HOUR, now)
    # Fix the measured input; thresholds below and above it select both paths.
    monkeypatch.setattr(dg, "_default_free_fn", lambda _root: lambda: 40 * _GB)
    calm = dg.collect(root=ext, env=env)
    # Both owners exist and neither root is past the max age: the GC keeps
    # them, no shared environment is idle, and the pressure pass does nothing
    # above the high-water mark.
    assert [result.operation for result in calm] == ["gc", "environments", "pressure"]
    assert [result.reclaimed for result in calm] == [[], [], []]
    # A high-water mark above any real volume puts the root under pressure.
    pressed = {
        **env,
        DISK_GUARD_HIGH_WATER_ENV: "1000000000",
        DISK_GUARD_TARGET_ENV: "1000000001",
    }
    gc_result, environments, pressure = dg.collect(root=ext, env=pressed)
    assert environments.reclaimed == []
    assert gc_result.reclaimed == []
    # A live lease is never retired, even under pressure (HF-1047).
    assert _reclaimed(pressure) == _resolved(
        path for kind, path in idle_roots.items() if kind != "cargo-target"
    )
    assert idle_roots["cargo-target"].is_dir()
    assert all(path.is_dir() for path in fresh_roots.values())


@pytest.mark.skipif(os.name == "nt", reason="POSIX flock")
@pytest.mark.parametrize(
    "kind,lock",
    [
        ("cargo-target", ".cargo-lock"),
        ("cargo-target", "debug/.cargo-lock"),
        ("cargo-target", "wasm32-wasip1/dev-fast/.cargo-lock"),
        ("cargo-target", "sessions/shard-7/debug/.cargo-lock"),
        ("cargo-target", "sessions/shard-7/wasm32-wasip1/release/.cargo-lock"),
        ("cargo-target", ".molt-toolchains/0123abcd/dev-fast/.cargo-lock"),
        (
            "cargo-target",
            ".molt-toolchains/0123abcd/wasm32-wasip1/dev-fast/.cargo-lock",
        ),
        (
            "cargo-target",
            "sessions/shard-7/.molt-toolchains/0123abcd/dev-fast/.cargo-lock",
        ),
        (
            "cargo-target",
            "sessions/shard-7/.molt-toolchains/0123abcd/"
            "wasm32-wasip1/dev-fast/.cargo-lock",
        ),
        ("cargo-target", ".molt-toolchains/0123abcd/dev-fast/.cargo-build-lock"),
        (
            "cargo-target",
            ".molt-toolchains/0123abcd/wasm32-wasip1/dev-fast/.cargo-build-lock",
        ),
        (
            "cargo-target",
            "sessions/shard-7/.molt-toolchains/0123abcd/dev-fast/.cargo-build-lock",
        ),
        (
            "cargo-target",
            "sessions/shard-7/.molt-toolchains/0123abcd/"
            "wasm32-wasip1/dev-fast/.cargo-build-lock",
        ),
        ("build-control", "build_locks/runtime.dev-fast.native.lock"),
        ("build-control", "diff_run.lock"),
        ("build-control", "backend_daemon/suite-leases/0123abcd/owner.lock"),
    ],
)
def test_a_held_lock_below_a_root_keeps_it(tmp_path, kind, lock):
    import fcntl

    ext, projects, env = _checkout_family(tmp_path)
    gone = projects / "gone"
    gone.mkdir()
    roots = _checkout_state(ext, gone)
    checkout_state.stamp_checkout_state(gone, env)
    gone.rmdir()
    root = roots[kind]
    held = root / lock
    held.parent.mkdir(parents=True, exist_ok=True)
    held.write_bytes(b"")
    now = time.time()
    _last_used(roots.values(), 60 * DAY, now)
    if kind == "cargo-target" and lock.startswith("sessions/"):
        # Keep the lock as the only live signal: creating its session above
        # otherwise supplies genuine recent activity after the root was aged.
        _last_used([root / "sessions" / "shard-7"], 60 * DAY, now)
    with open(held, "a+b") as handle:
        fcntl.flock(handle.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
        assert dg.build_lock_held(root)
        assert str(root.resolve()) not in _reclaimed(_gc(ext, env, now))
        assert root.is_dir()
    assert not dg.build_lock_held(root)
    assert str(root.resolve()) in _reclaimed(_gc(ext, env, now))


def test_build_control_binds_only_to_the_target_that_names_it(tmp_path):
    ext, projects, env = _checkout_family(tmp_path)
    gone, other = projects / "gone", projects / "other"
    gone.mkdir()
    other.mkdir()
    roots = _checkout_state(ext, gone)
    other_roots = _checkout_state(ext, other)
    checkout_state.stamp_checkout_state(gone, env)
    checkout_state.stamp_checkout_state(other, env)
    control = roots["build-control"]
    owner = checkout_state.read_checkout_owner(control)
    assert owner == checkout_state.CheckoutOwner(
        roots["cargo-target"].resolve(), "build-control"
    )
    # A valid record from another target's build control does not bind here.
    (control / checkout_state.OWNER_RECORD).write_bytes(
        (other_roots["build-control"] / checkout_state.OWNER_RECORD).read_bytes()
    )
    gone.rmdir()
    other.rmdir()
    now = time.time()
    _last_used([*roots.values(), *other_roots.values()], 3 * HOUR, now)
    reclaimed = _reclaimed(_gc(ext, env, now))
    assert str(control.resolve()) not in reclaimed
    assert str(other_roots["build-control"].resolve()) in reclaimed


# --- HF-313: a pinned session's target retires by its own last use ----------

LONG_SESSION = "agent-unit-agent-440e87baa421421f9c0d6f2e-67518"


def _session(ext: Path, checkout: Path, session_id: str) -> tuple[Path, Path]:
    """Materialize a pinned session's target and build control by their producers."""
    from molt.build_state_layout import build_state_root

    target = dx.cargo_target_dir_for_artifact_root(
        ext, session_id, source_root=checkout
    )
    control = build_state_root(
        project_root=checkout,
        cargo_target=target,
        environment={"MOLT_EXT_ROOT": str(ext)},
    )
    for root in (target, control):
        root.mkdir(parents=True)
        (root / "payload.bin").write_bytes(b"\0" * 64)
    (target / "CACHEDIR.TAG").touch()
    checkout_state.record_checkout_target_use(target, checkout=checkout)
    checkout_state.record_build_control_use(control, cargo_target=target)
    return target, control


def _pressed(env: dict[str, str]) -> dict[str, str]:
    """``env`` with a high-water mark above any real volume."""
    from molt.disk_capacity import DISK_GUARD_HIGH_WATER_ENV, DISK_GUARD_TARGET_ENV

    return {
        **env,
        DISK_GUARD_HIGH_WATER_ENV: "1000000000",
        DISK_GUARD_TARGET_ENV: "1000000001",
    }


def test_producers_place_session_targets_where_the_guard_looks(tmp_path):
    ext, projects, _env = _checkout_family(tmp_path)
    checkout = projects / "alpha"
    checkout.mkdir()
    shared = [
        dx.cargo_target_dir_for_artifact_root(ext, session, source_root=checkout)
        for session in ("shard-7", LONG_SESSION)
    ]
    # A plain clone keeps its target, and its sessions, inside the checkout.
    clone = dx.cargo_target_dir_for_artifact_root(
        checkout, "shard-7", source_root=checkout
    )
    legacy = ext / "target" / "sessions" / "diff-59785"
    for path in (*shared, clone, legacy):
        path.mkdir(parents=True)
    found = {path.resolve() for path in checkout_state.session_target_dirs(ext)}
    assert found == {path.resolve() for path in (*shared, legacy)}
    assert checkout_state.session_target_dirs(checkout) == [clone]
    for path, root in [*((path, ext) for path in shared), (clone, checkout)]:
        assert checkout_state.is_session_target(path, root)
        assert dg._is_reclaimable(path, root) == ("session-target")
    holder = shared[0].parent.parent
    foreign = [
        holder / "sessions" / "a.b",
        holder / "sessions" / ("x" * 33),
        ext / "target" / "checkouts" / "notes" / "sessions" / "shard-7",
        ext / "elsewhere" / "sessions" / "shard-7",
    ]
    for path in foreign:
        path.mkdir(parents=True)
    (holder / "sessions" / "linked").symlink_to(shared[1], target_is_directory=True)
    for path in (*foreign, holder, holder / "sessions"):
        assert not checkout_state.is_session_target(path, ext)
        assert dg._is_reclaimable(path, ext) != ("session-target")
    after = {path.resolve() for path in checkout_state.session_target_dirs(ext)}
    assert after == found


def test_an_idle_session_target_retires_and_a_recent_one_stays(tmp_path):
    ext, projects, env = _checkout_family(tmp_path)
    live = projects / "live"
    live.mkdir()
    roots = _checkout_state(ext, live)
    idle, idle_control = _session(ext, live, "idle")
    recent, recent_control = _session(ext, live, "recent")
    legacy = ext / "target" / "sessions" / "legacy"
    legacy.mkdir(parents=True)
    checkout_state.stamp_checkout_state(live, env)
    now = time.time()
    _last_used(roots.values(), 1 * HOUR, now)
    _last_used([idle, idle_control, legacy], 7 * HOUR, now)
    _last_used([recent, recent_control], 5 * HOUR, now)

    result = _gc(ext, env, now)

    # The session goes, then its build control, whose owner it was.
    assert _reclaimed(result) == _resolved([idle, idle_control, legacy])
    assert {row["path"]: row["kind"] for row in result.reclaimed}[
        str(idle.resolve())
    ] == "session-target"
    assert result.errors == []
    assert all(path.is_dir() for path in (recent, recent_control, *roots.values()))
    shorter = {**env, checkout_state.SESSION_IDLE_ENV: "4"}
    assert _reclaimed(_gc(ext, shorter, now)) == _resolved([recent, recent_control])
    assert all(path.is_dir() for path in roots.values())


@pytest.mark.usefixtures("developer_host_context")
def test_a_session_use_keeps_its_target_from_retiring(tmp_path, monkeypatch):
    from molt.cli import runtime_paths

    ext, projects, env = _checkout_family(tmp_path)
    checkout = projects / "alpha"
    checkout.mkdir()
    roots = _checkout_state(ext, checkout)
    session, _control = _session(ext, checkout, "shard-7")
    checkout_state.stamp_checkout_state(checkout, env)
    stamp = session / checkout_state.LAST_USE_STAMP

    def idle_for(hours: float) -> float:
        now = time.time()
        _last_used([*roots.values(), session], hours * HOUR, now)
        assert now - checkout_state.checkout_state_last_use(session) >= hours * HOUR
        return now

    # The run context selects the session's target and records the use.
    idle_for(7)
    selected = dx.RunContext(checkout, session_prefix="t").canonical_env(
        {
            "PATH": "/usr/bin:/bin",
            "MOLT_EXT_ROOT": str(ext),
            "MOLT_SESSION_ID": "shard-7",
        }
    )
    assert Path(selected["CARGO_TARGET_DIR"]) == session
    assert time.time() - stamp.stat().st_mtime < 60
    assert str(session.resolve()) not in _reclaimed(_gc(ext, env, time.time()))

    # A CLI build that resolves the session's target records the use too.
    idle_for(7)
    monkeypatch.setenv("CARGO_TARGET_DIR", str(session))
    monkeypatch.setattr(runtime_paths, "_CARGO_TARGET_ROOTS", {})
    assert runtime_paths._cargo_target_root(checkout) == session
    assert time.time() - stamp.stat().st_mtime < 60
    assert str(session.resolve()) not in _reclaimed(_gc(ext, env, time.time()))

    # Without a use it retires.
    now = idle_for(7)
    assert str(session.resolve()) in _reclaimed(_gc(ext, env, now))

    # Main's local target/sessions layout uses the same lifetime protocol.
    local = ext / "target" / "sessions" / "local-reader"
    local.mkdir(parents=True)
    checkout_state.record_checkout_target_use(local, checkout=ext)
    assert (local / checkout_state.LAST_USE_STAMP).is_file()
    with checkout_state.checkout_state_use(((local, None),)):
        _last_used([local], 40 * DAY, now)
        assert str(local.resolve()) not in _reclaimed(_gc(ext, env, now))
        assert local.is_dir()
    _last_used([local], 40 * DAY, now)
    assert str(local.resolve()) in _reclaimed(_gc(ext, env, now))


def test_pressure_evicts_session_targets_by_last_use_outside_the_window(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from molt.memory_guard_paths import active_guard_marker_dirs_of

    ext, projects, env = _checkout_family(tmp_path)
    live = projects / "live"
    live.mkdir()
    roots = _checkout_state(ext, live)
    ages = {"older": 5 * HOUR, "old": 3 * HOUR, "recent": 1 * HOUR}
    sessions = {name: _session(ext, live, name) for name in ages}
    checkout_state.stamp_checkout_state(live, env)
    # A guard elsewhere in the artifact root says nothing about these roots.
    markers = active_guard_marker_dirs_of(ext)[0]
    markers.mkdir(parents=True)
    _guard_marker(markers, 4242, "child_running")
    now = time.time()
    targets = {name: pair[0] for name, pair in sessions.items()}
    # Only the session targets are outside the protection window.
    _last_used([*roots.values(), *(pair[1] for pair in sessions.values())], HOUR, now)
    for name, age in ages.items():
        _last_used([targets[name]], age, now)
    # Every session is inside its idle limit, so the GC keeps them all.
    assert _gc(ext, env, now).reclaimed == []
    probed: set[Path] = set()
    root_lock_held = dg.target_lock_held

    def observe_lock_probe(path: Path, scope_roots: Sequence[Path]) -> bool:
        probed.add(path)
        return root_lock_held(path, scope_roots)

    monkeypatch.setattr(dg, "target_lock_held", observe_lock_probe)
    volume = _SimulatedVolume(
        start_free=1 * _GB, sized={targets["older"]: 50 * _GB, targets["old"]: 50 * _GB}
    )

    def evict():
        return dg.ensure_free(
            root=ext, config=_cfg(), env=env, free_bytes_fn=volume, now_fn=lambda: now
        )

    first = evict()
    assert _reclaimed(first) == {str(targets["older"].resolve())}
    assert targets["older"] in probed
    assert roots["cargo-target"] not in probed
    assert targets["recent"] not in probed
    assert targets["old"].is_dir()
    volume.start_free = -100 * _GB
    pressed = evict()
    assert str(targets["old"].resolve()) in _reclaimed(pressed)
    assert targets["recent"].is_dir(), "a session used within the window survives"
    reasons = {row["path"]: row["reason"] for row in pressed.skipped}
    assert reasons[str(targets["recent"].resolve())] == (
        "used within the protection window"
    )


@pytest.mark.skipif(os.name == "nt", reason="POSIX flock")
@pytest.mark.parametrize(
    "where,lock",
    [
        ("target", ".cargo-lock"),
        ("target", "debug/.cargo-lock"),
        ("target", "wasm32-wasip1/release/.cargo-lock"),
        ("target", ".molt-toolchains/0123abcd/dev-fast/.cargo-lock"),
        ("target", ".molt-toolchains/0123abcd/wasm32-wasip1/dev-fast/.cargo-lock"),
        ("target", ".molt-toolchains/0123abcd/dev-fast/.cargo-build-lock"),
        (
            "target",
            ".molt-toolchains/0123abcd/wasm32-wasip1/dev-fast/.cargo-build-lock",
        ),
        ("control", "build_locks/runtime.dev-fast.native.lock"),
        ("control", "diff_run.lock"),
        ("control", "backend_daemon/suite-leases/0123abcd/owner.lock"),
    ],
)
def test_a_held_lock_keeps_a_session_target(tmp_path, where, lock):
    import fcntl

    ext, projects, env = _checkout_family(tmp_path)
    gone = projects / "gone"
    gone.mkdir()
    roots = _checkout_state(ext, gone)
    session, control = _session(ext, gone, "shard-7")
    checkout_state.stamp_checkout_state(gone, env)
    gone.rmdir()
    held = (session if where == "target" else control) / lock
    held.parent.mkdir(parents=True, exist_ok=True)
    held.write_bytes(b"")
    now = time.time()
    _last_used([*roots.values(), session, control], 60 * DAY, now)
    target = roots["cargo-target"]
    with open(held, "a+b") as handle:
        fcntl.flock(handle.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
        for result in (
            _gc(ext, env, now),
            dg.ensure_free(root=ext, config=_cfg(), env=_pressed(env), log=False),
        ):
            kept = {str(session.resolve()), str(target.resolve())}
            assert not kept & _reclaimed(result)
        # The checkout's retirement keeps the target that holds the session.
        retired = dg.reclaim_checkout_state(gone, root=ext, env=env)
        assert {row["path"]: row["reason"] for row in retired.skipped}[
            str(target.resolve())
        ] == "lock-held"
        assert session.is_dir()
        # Build control is a root of its own: only its own lock keeps it.
        assert control.is_dir() is (where == "control")
    released = _gc(ext, env, now)
    assert str(target.resolve()) in _reclaimed(released)
    # The session went with its target; the GC does not try it again.
    assert released.errors == []
    assert not session.exists() and not control.exists()


def test_a_checkout_targets_retirement_takes_its_sessions_along(tmp_path):
    ext, projects, env = _checkout_family(tmp_path)
    retired, orphan = projects / "retired", projects / "orphan"
    retired.mkdir()
    orphan.mkdir()
    retired_roots = _checkout_state(ext, retired)
    retired_session, retired_control = _session(ext, retired, "shard-7")
    orphan_roots = _checkout_state(ext, orphan)
    orphan_session, orphan_control = _session(ext, orphan, "shard-7")
    checkout_state.stamp_checkout_state(retired, env)
    checkout_state.stamp_checkout_state(orphan, env)
    retired.rmdir()
    orphan.rmdir()

    # The owner's retirement takes a session used a moment ago.
    result = dg.reclaim_checkout_state(retired, root=ext, env=env)
    assert _reclaimed(result) == _resolved([*retired_roots.values(), retired_control])
    assert not retired_session.exists() and not retired_control.exists()

    # The GC retires an orphaned target with its session, inside the session's
    # idle limit, and the session's build control after it.
    now = time.time()
    _last_used([*orphan_roots.values(), orphan_session, orphan_control], 3 * HOUR, now)
    collected = _gc(ext, env, now)
    assert _reclaimed(collected) == _resolved([*orphan_roots.values(), orphan_control])
    assert collected.errors == []
    assert not orphan_session.exists()


@pytest.mark.parametrize("operation", ["gc", "pressure", "retire"])
@pytest.mark.parametrize("marker", ["MOLT_SESSION_ID", "CARGO_TARGET_DIR"])
def test_a_running_builds_session_target_is_never_reclaimed(
    tmp_path, operation, marker
):
    ext, projects, env = _checkout_family(tmp_path)
    gone = projects / "gone"
    gone.mkdir()
    roots = _checkout_state(ext, gone)
    session, control = _session(ext, gone, LONG_SESSION)
    checkout_state.stamp_checkout_state(gone, env)
    gone.rmdir()
    now = time.time()
    _last_used([*roots.values(), session, control], 60 * DAY, now)
    running = {
        **env,
        marker: LONG_SESSION if marker == "MOLT_SESSION_ID" else str(session),
    }
    if operation == "gc":
        result = _gc(ext, running, now)
    elif operation == "pressure":
        result = dg.ensure_free(
            root=ext,
            config=_cfg(),
            env=running,
            free_bytes_fn=lambda: 1,
            now_fn=lambda: now,
            log=False,
        )
    else:
        result = dg.reclaim_checkout_state(gone, root=ext, env=running)
    assert session.is_dir()
    assert not {str(session.resolve()), str(roots["cargo-target"].resolve())} & (
        _reclaimed(result)
    )
    if operation != "gc":
        reasons = {row["path"]: row["reason"] for row in result.skipped}
        assert reasons[str(roots["cargo-target"].resolve())] == "protected"


def test_checkout_session_use_does_not_refresh_idle_siblings_or_controls(tmp_path):
    ext, projects, env = _checkout_family(tmp_path)
    source = projects / "source"
    source.mkdir()
    parent = _checkout_state(ext, source)["cargo-target"]
    chosen, chosen_control = _session(ext, source, "chosen")
    idle, idle_control = _session(ext, source, "idle")
    now = time.time()
    _last_used([idle, idle_control, chosen, chosen_control, parent], 10 * DAY, now)
    old = {
        root: checkout_state.checkout_state_last_use(root)
        for root in (idle, idle_control)
    }
    checkout_state.stamp_checkout_state(
        source, {**env, "CARGO_TARGET_DIR": str(chosen)}
    )
    assert all(
        checkout_state.checkout_state_last_use(root) == stamp
        for root, stamp in old.items()
    )
    assert all(
        checkout_state.checkout_state_last_use(root) > now - HOUR
        for root in (parent, chosen, chosen_control)
    )
    assert checkout_state.bound_checkout_owner(chosen, ext).path == source.resolve()


def test_nested_checkout_candidates_count_bytes_once_and_continue_pressure_plan(
    tmp_path,
):
    parent = dg.Candidate(tmp_path / "parent", "sessions", 900, size=11)
    child = dg.Candidate(parent.path / "child", "sessions", 800, size=10)
    other = dg.Candidate(tmp_path / "other", "sessions", 950, size=10)
    plan = dg.plan_reclaim(
        [child, parent, other],
        free_bytes=0,
        high_water_bytes=20,
        target_bytes=20,
        now=1000,
        min_idle_s=0,
    )
    assert [item.path for item in plan.selected] == [parent.path, other.path]
    assert dg.gc_plan([child, parent], now=1000, min_idle_s=0) == [parent]


def test_checkout_session_foreign_record_and_name_do_not_grant_orphan_custody(tmp_path):
    ext, projects, env = _checkout_family(tmp_path)
    gone, other = projects / "gone", projects / "other"
    gone.mkdir()
    other.mkdir()
    child, control = _session(ext, gone, "valid")
    foreign, _ = _session(ext, other, "foreign")
    (child / checkout_state.OWNER_RECORD).write_bytes(
        (foreign / checkout_state.OWNER_RECORD).read_bytes()
    )
    invalid = child.parent / ("a" * 33)
    invalid.mkdir()
    gone.rmdir()
    other.rmdir()
    now = time.time()
    _last_used([child, control, invalid], 3 * HOUR, now)
    assert checkout_state.bound_checkout_owner(child, ext) is None
    assert checkout_state.checkout_state_kind_of(invalid, ext) is None
    _gc(ext, env, now)
    assert child.is_dir() and invalid.is_dir()


@pytest.mark.parametrize("operation", ["gc", "pressure", "retirement"])
@pytest.mark.parametrize("selected", ["session", "control"])
def test_managed_shared_use_retains_idle_root_through_actual_operation(
    tmp_path, operation, selected
):
    ext, projects, env = _checkout_family(tmp_path)
    source = projects / "gone"
    source.mkdir()
    roots = _checkout_state(ext, source)
    checkout_state.stamp_checkout_state(source, env)
    child, control = _session(ext, source, "long-reader")
    chosen = {"session": child, "control": control}[selected]
    owner = checkout_state.bound_checkout_owner(chosen, ext)
    now = time.time()
    with checkout_state.checkout_state_use(((chosen, owner),)):
        source.rmdir()
        # No activity heartbeat or two-hour grace can explain the retention.
        _last_used([*roots.values(), child, control], 40 * DAY, now)
        if operation == "gc":
            result = _gc(ext, env, now)
        elif operation == "pressure":
            result = dg.ensure_free(
                root=ext,
                env=env,
                config=_cfg(),
                now_fn=lambda: now,
                free_bytes_fn=lambda: 1,
                log=False,
            )
        else:
            result = dg.reclaim_checkout_state(source, root=ext, env=env)
        assert chosen.is_dir()
        assert str(chosen.resolve()) not in _reclaimed(result)
        assert roots["cargo-target"].is_dir()
    # Ordinary eviction is allowed again once use ends and policy ages it.
    _last_used(
        [root for root in (*roots.values(), child, control) if root.exists()],
        40 * DAY,
        now,
    )
    reclaimed = {Path(path) for path in _reclaimed(_gc(ext, env, now))}
    assert not chosen.exists()
    assert any(path == chosen or path in chosen.parents for path in reclaimed)


@pytest.mark.parametrize("primary", [None, "body-failure"])
def test_checkout_completion_preserves_primary_error_and_releases_use(
    tmp_path, monkeypatch, primary
):
    selected = tmp_path / "target" / "lane-publication"
    selected.mkdir(parents=True)
    original = checkout_state._record_checkout_state_use
    calls = 0
    failure = OSError("completion disk full")
    body_error = ValueError("independent body failure")

    def publish(root):
        nonlocal calls
        calls += 1
        if calls == 2:
            raise failure
        original(root)

    monkeypatch.setattr(checkout_state, "_record_checkout_state_use", publish)
    with pytest.raises(ValueError if primary else OSError) as caught:
        with checkout_state.checkout_state_use(((selected, None),)):
            if primary:
                raise body_error
    assert caught.value is (body_error if primary else failure)
    if primary:
        assert any("completion disk full" in note for note in body_error.__notes__)
    with checkout_state.checkout_state_retirement(selected) as available:
        assert available


@pytest.mark.parametrize("new_use", ["stamp", "held-lock"])
def test_gc_revalidates_live_use_after_policy_selection(tmp_path, monkeypatch, new_use):
    from molt import file_locks

    ext, projects, env = _checkout_family(tmp_path)
    source = projects / "source"
    source.mkdir()
    child, control = _session(ext, source, "started-after-selection")
    parent = child.parent.parent
    now = time.time()
    _last_used([child, parent, control], 40 * DAY, now)
    original = dg._retention_candidates
    handles = []
    planned = False

    def after_policy(*args, **kwargs):
        nonlocal planned
        candidates = original(*args, **kwargs)
        if candidates and not kwargs.get("build_control") and not planned:
            planned = True
            # The live checkout's target is never a candidate; its idle
            # session is (HF-1047).
            assert any(c.path == child and not c.lock_held for c in candidates)
            if new_use == "stamp":
                checkout_state.record_checkout_state_use(child, now=now)
            else:
                handles.append(
                    file_locks._acquire_file_lock(
                        child / "debug" / ".cargo-lock",
                        timeout_s=1,
                        timeout_message="busy fixture",
                    )
                )
        return candidates

    monkeypatch.setattr(dg, "_retention_candidates", after_policy)
    try:
        result = _gc(ext, env, now)
        assert planned and parent.is_dir() and child.is_dir()
        assert not _reclaimed(result) & _resolved([parent, child])
    finally:
        for handle in handles:
            file_locks._release_file_lock(handle)


def test_retirement_finishes_before_later_user_recreates_root(tmp_path):
    ext, projects, env = _checkout_family(tmp_path)
    source = projects / "source"
    source.mkdir()
    child, control = _session(ext, source, "later-user")
    parent = child.parent.parent
    source.rmdir()  # Only a removed owner retires a leased target.
    now = time.time()
    _last_used([child, parent, control], 40 * DAY, now)
    assert str(parent.resolve()) in _reclaimed(_gc(ext, env, now))
    assert not child.exists()
    with checkout_state.checkout_state_use(
        ((child, checkout_state.CheckoutOwner(source, "cargo-target")),)
    ):
        child.mkdir(parents=True)
        (child / "new.bin").write_bytes(b"new user")
    assert checkout_state.bound_checkout_owner(child, ext).path == source.resolve()
    assert (child / "new.bin").read_bytes() == b"new user"


@pytest.mark.skipif(
    os.name != "nt", reason="actual Windows missing-component case aliases"
)
def test_managed_case_alias_use_contends_before_root_materialization(tmp_path):
    from molt.checkout_state import (
        CheckoutOwner,
        checkout_state_use,
        checkout_state_retirement,
    )
    from molt.dx import checkout_component

    checkout = tmp_path / "project"
    checkout.mkdir()
    artifact = tmp_path / "artifacts"
    artifact.mkdir()
    parent = artifact / "target" / "checkouts" / checkout_component(checkout)
    session = parent / "sessions" / "reader"
    alias = Path(str(session).swapcase())
    assert not session.exists()
    with checkout_state_use(((alias, CheckoutOwner(checkout, "cargo-target")),)):
        alias.mkdir(parents=True)
        for root in (parent, session):
            with checkout_state_retirement(root) as admitted:
                assert not admitted
    for root in (parent, session):
        with checkout_state_retirement(root) as admitted:
            assert admitted


@pytest.mark.parametrize(
    "relative,retained",
    [
        ("target/custom-scope", True),
        ("cargo-target-scope", False),  # The flat legacy layout is retired.
        ("target/.molt_state", False),
        ("target/debug", False),
        ("target/checkouts", False),
        ("target/.disk_guard", False),
        ("target/DEBUG", False),
        ("target/.MOLT_STATE", False),
        ("target/CACHEDIR.TAG", False),
        ("arbitrary/caller-output", False),
    ],
)
def test_structural_use_scope_never_adopts_an_owner_or_deletion_permission(
    tmp_path, relative, retained
):
    selected = tmp_path / relative
    if sys.platform == "darwin" and relative == "target/DEBUG":
        # Default APFS may resolve this alias to an existing protected root.
        (tmp_path / "target/debug").mkdir(parents=True)
    selected.mkdir(parents=True, exist_ok=True)
    (selected / "payload").write_bytes(b"caller data")
    with checkout_state.checkout_state_use(((selected, None),)):
        assert (selected / checkout_state.LAST_USE_STAMP).exists() is retained
        with checkout_state.checkout_state_retirement(selected) as available:
            assert available is not retained
    assert (tmp_path / "target/.disk_guard/checkout-state-locks").exists() is retained
    assert not (selected / checkout_state.OWNER_RECORD).exists()
    assert (selected / "payload").read_bytes() == b"caller data"
    if not retained:
        assert dg._is_reclaimable(selected, tmp_path) is None


@pytest.fixture
def completed_incremental(tmp_path):
    from molt.checkout_state import record_checkout_owner

    root = tmp_path / "artifacts"
    source = tmp_path / "source"
    source.mkdir()
    session = (
        root / "target/checkouts" / dx.checkout_component(source) / "sessions/finished"
    )
    build = session / ".molt-toolchains" / ("a" * 64)
    cache = build / "release/incremental"
    unit = cache / "sample-session"
    unit.mkdir(parents=True)
    (unit / "query-cache.bin").write_bytes(b"discardable generated cache")
    (cache / "sample.lock").touch()
    (cache.parent / ".cargo-build-lock").touch()
    (session / "release").mkdir()
    (session / "release/.cargo-lock").touch()
    record_checkout_owner(session, owner=source, kind="cargo-target")
    for name in (
        "deps/keep.rlib",
        "build/keep",
        ".fingerprint/keep",
        "keep.generation.json",
    ):
        kept = cache.parent / name
        kept.parent.mkdir(exist_ok=True)
        kept.write_bytes(b"retain product and evidence")
    argv = [
        "/toolchain/bin/cargo",
        "build",
        "--profile",
        "release",
        "--locked",
        "--config",
        "build.build-dir=" + json.dumps(str(build)),
        "--config",
        "build.target-dir=" + json.dumps(str(session)),
    ]
    # Guard history is keyed by pid (memory_guard_paths.retired_guard_marker_pid_dir).
    retired = root / "tmp/memory_guard/retired/761"
    retired.mkdir(parents=True)
    receipt = _guard_marker(retired, 761, "completed")
    payload = json.loads(receipt.read_text(encoding="utf-8"))
    payload.update(
        cwd=str(source),
        command=argv,
        launch_command=argv,
        returncode=0,
        child_returncode=0,
        descendants_closed=True,
    )
    payload["child_process"]["command"] = argv
    receipt.write_text(json.dumps(payload), encoding="utf-8")
    return root, source, session, cache, receipt


def _incremental_plan(fixture, **kwargs):
    root, _, _, cache, receipt = fixture
    return dg.retire_cargo_incremental(
        cache, root=root, guard_receipt=receipt, env={}, **kwargs
    )


def test_incremental_retirement_removes_only_reviewed_cache(completed_incremental):
    root, _, session, cache, receipt = completed_incremental
    receipt_bytes = receipt.read_bytes()
    # A real hardlink into retained deps must remain byte-identical and its
    # storage must never be counted as reclaimed merely by unlinking the cache.
    kept = cache.parent / "deps/keep.rlib"
    os.link(kept, cache / "sample-session/external.rmeta")
    plan = _incremental_plan(completed_incremental)
    assert plan["applied"] is False and cache.is_dir()
    assert (
        plan["externally_linked_bytes_retained"]
        == getattr(kept.stat(), "st_blocks", 0) * 512
    )
    result = _incremental_plan(
        completed_incremental,
        apply=True,
        expected_inventory_sha256=plan["inventory_sha256"],
    )
    assert result["applied"] is True and not cache.exists()
    assert session.is_dir() and receipt.read_bytes() == receipt_bytes
    assert (
        kept.read_bytes() == b"retain product and evidence"
        and kept.stat().st_nlink == 1
    )
    for name in ("build/keep", ".fingerprint/keep", "keep.generation.json"):
        assert (cache.parent / name).read_bytes() == b"retain product and evidence"
    assert (cache.parent / ".cargo-build-lock").exists()


@pytest.mark.parametrize("relative", ["deps", "build", ".fingerprint", ".", "../.."])
def test_incremental_retirement_refuses_outside_scope(completed_incremental, relative):
    root, _, _, cache, receipt = completed_incremental
    with pytest.raises(ValueError):
        dg.retire_cargo_incremental(
            cache.parent / relative,
            root=root,
            guard_receipt=receipt,
            env={},
            apply=True,
            expected_inventory_sha256="0" * 64,
        )
    assert cache.is_dir()


@pytest.mark.parametrize(
    "field,value",
    [
        ("returncode", False),
        ("child_returncode", False),
        ("returncode", 1),
        ("descendants_closed", False),
        ("status", "child_running"),
        ("cwd", "/foreign"),
    ],
)
def test_incremental_retirement_requires_real_terminal_custody(
    completed_incremental, field, value
):
    receipt = completed_incremental[-1]
    payload = json.loads(receipt.read_text(encoding="utf-8"))
    payload[field] = value
    receipt.write_text(json.dumps(payload), encoding="utf-8")
    with pytest.raises(ValueError):
        _incremental_plan(completed_incremental)
    assert completed_incremental[-2].is_dir()


@pytest.mark.parametrize("kind", ["managed-reader", "cargo-build", "cargo-output"])
def test_incremental_retirement_refuses_live_owners(completed_incremental, kind):
    from contextlib import ExitStack
    from molt.checkout_state import checkout_state_use
    from molt.file_locks import _try_acquire_file_lock, _release_file_lock

    _, _, session, cache, _ = completed_incremental
    with ExitStack() as stack:
        if kind == "managed-reader":
            stack.enter_context(checkout_state_use(((session, None),), publish=False))
        else:
            name = ".cargo-build-lock" if kind == "cargo-build" else ".cargo-lock"
            lock = (
                cache.parent if kind == "cargo-build" else session / "release"
            ) / name
            handle = _try_acquire_file_lock(lock)
            assert handle is not None
            stack.callback(_release_file_lock, handle)
        with pytest.raises(ValueError, match="live|active"):
            _incremental_plan(completed_incremental)
    assert cache.is_dir()


def test_incremental_retirement_does_not_require_a_surviving_source(
    completed_incremental,
):
    _, source, _, cache, _ = completed_incremental
    source.rmdir()
    plan = _incremental_plan(completed_incremental)
    _incremental_plan(
        completed_incremental,
        apply=True,
        expected_inventory_sha256=plan["inventory_sha256"],
    )
    assert not cache.exists()


@pytest.mark.parametrize(
    "change",
    [
        "payload",
        "receipt",
        "new-file",
        "symlink",
        "missing-lock",
        "missing-output-lock",
    ],
)
def test_incremental_retirement_rejects_changed_review(
    completed_incremental, change, tmp_path
):
    _, _, session, cache, receipt = completed_incremental
    plan = _incremental_plan(completed_incremental)
    if change == "payload":
        (cache / "sample-session/query-cache.bin").write_bytes(b"different")
    elif change == "receipt":
        receipt.write_text(receipt.read_text(encoding="utf-8") + "\n", encoding="utf-8")
    elif change == "new-file":
        (cache / "sample-session/added.o").write_bytes(b"new")
    elif change == "symlink":
        outside = tmp_path / "valuable.bin"
        outside.write_bytes(b"keep")
        selected = cache / "sample-session/query-cache.bin"
        selected.unlink()
        selected.symlink_to(outside)
    elif change == "missing-lock":
        (cache.parent / ".cargo-build-lock").unlink()
    else:
        (session / "release/.cargo-lock").unlink()
    with pytest.raises((ValueError, OSError)):
        _incremental_plan(
            completed_incremental,
            apply=True,
            expected_inventory_sha256=plan["inventory_sha256"],
        )
    assert cache.is_dir()
    if change == "symlink":
        assert outside.read_bytes() == b"keep"


@pytest.mark.parametrize("replacement", ["lock", "receipt", "owner"])
def test_incremental_retirement_rechecks_after_final_inventory(
    completed_incremental, monkeypatch, replacement
):
    _, _, session, cache, receipt = completed_incremental
    plan = _incremental_plan(completed_incremental)
    original = dg._incremental_inventory
    calls = 0

    def changed(path):
        nonlocal calls
        value = original(path)
        calls += 1
        if calls == 2:
            if replacement == "lock":
                lock = cache.parent / ".cargo-build-lock"
                lock.rename(lock.with_suffix(".old"))
                lock.touch()
            elif replacement == "receipt":
                receipt.write_text(
                    receipt.read_text(encoding="utf-8") + "\n", encoding="utf-8"
                )
            else:
                (session / ".molt-state-owner.json").write_text("{}", encoding="utf-8")
        return value

    monkeypatch.setattr(dg, "_incremental_inventory", changed)
    with pytest.raises(ValueError, match="changed|owner"):
        _incremental_plan(
            completed_incremental,
            apply=True,
            expected_inventory_sha256=plan["inventory_sha256"],
        )
    assert cache.is_dir()


def test_incremental_retirement_cli_requires_review_before_apply(
    completed_incremental, capsys
):
    root, _, _, cache, receipt = completed_incremental
    argv = [
        "--root",
        str(root),
        "--retire-cargo-incremental",
        str(cache),
        "--guard-receipt",
        str(receipt),
    ]
    assert dg.main(argv) == 0
    plan = json.loads(capsys.readouterr().out)
    assert not plan["applied"] and cache.exists()
    assert dg.main([*argv, "--apply"]) == 1
    assert "reviewed" in capsys.readouterr().out and cache.exists()


def test_incremental_retirement_targeted_profile(completed_incremental):
    _, _, session, cache, receipt = completed_incremental
    build = cache.parent.parent
    (build / "wasm32-wasip1").mkdir()
    cache.parent.rename(build / "wasm32-wasip1/release")
    (session / "wasm32-wasip1").mkdir()
    (session / "release").rename(session / "wasm32-wasip1/release")
    payload = json.loads(receipt.read_text(encoding="utf-8"))
    for argv in (
        payload["command"],
        payload["launch_command"],
        payload["child_process"]["command"],
    ):
        argv.extend(["--target", "wasm32-wasip1"])
    receipt.write_text(json.dumps(payload), encoding="utf-8")
    fixture = (
        *completed_incremental[:3],
        build / "wasm32-wasip1/release/incremental",
        receipt,
    )
    plan = _incremental_plan(fixture)
    _incremental_plan(
        fixture, apply=True, expected_inventory_sha256=plan["inventory_sha256"]
    )
    assert not fixture[-2].exists()
    assert (
        fixture[-2].parent / "deps/keep.rlib"
    ).read_bytes() == b"retain product and evidence"


def test_incremental_retirement_refuses_indirect_ancestor(completed_incremental):
    root, _, session, cache, receipt = completed_incremental
    actual = session.with_name("retained-session")
    session.rename(actual)
    session.symlink_to(actual, target_is_directory=True)
    with pytest.raises(ValueError, match="link|junction"):
        dg.retire_cargo_incremental(cache, root=root, guard_receipt=receipt, env={})
    assert (actual / cache.relative_to(session)).is_dir()


def test_incremental_deletion_error_retains_payload_and_success_receipt(
    completed_incremental, monkeypatch
):
    _, _, _, cache, receipt = completed_incremental
    original_receipt = receipt.read_bytes()
    plan = _incremental_plan(completed_incremental)

    def deny_deletion(path, *, owning_root=None):
        return False, "injected storage error"

    monkeypatch.setattr(dg, "delete_path", deny_deletion)
    with pytest.raises(OSError, match="injected storage error"):
        _incremental_plan(
            completed_incremental,
            apply=True,
            expected_inventory_sha256=plan["inventory_sha256"],
        )
    assert (
        cache / "sample-session/query-cache.bin"
    ).read_bytes() == b"discardable generated cache"
    assert receipt.read_bytes() == original_receipt
    assert (cache.parent / "deps/keep.rlib").exists()


@pytest.mark.skipif(os.name == "nt", reason="independent POSIX flock holder")
@pytest.mark.parametrize("name", [".cargo-lock", ".cargo-build-lock"])
def test_incremental_retirement_observes_native_cargo_locks(
    completed_incremental, name
):
    import fcntl

    _, _, session, cache, _ = completed_incremental
    lock = (cache.parent if name == ".cargo-build-lock" else session / "release") / name
    with lock.open("a+b") as handle:
        fcntl.flock(handle.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
        with pytest.raises(ValueError, match="active|live"):
            _incremental_plan(completed_incremental)
    assert cache.is_dir()


@pytest.mark.parametrize("missing", ["receipt", "cache"])
def test_incremental_retirement_refuses_missing_admission_inputs(
    completed_incremental, missing
):
    _, _, _, cache, receipt = completed_incremental
    plan = _incremental_plan(completed_incremental)
    selected = receipt if missing == "receipt" else cache
    retained = selected.with_name(selected.name + ".retained")
    selected.rename(retained)
    with pytest.raises((ValueError, OSError)):
        _incremental_plan(
            completed_incremental,
            apply=True,
            expected_inventory_sha256=plan["inventory_sha256"],
        )
    assert retained.exists()
    assert (
        cache.parent / "deps/keep.rlib"
    ).read_bytes() == b"retain product and evidence"


@pytest.mark.skipif(os.name == "nt", reason="independent POSIX flock oracle")
def test_incremental_retirement_holds_both_split_locks_through_deletion(
    completed_incremental, monkeypatch
):
    import fcntl

    _, _, session, cache, _ = completed_incremental
    plan = _incremental_plan(completed_incremental)
    original = dg.delete_path
    observed = []

    def check_locks(path, *args, **kwargs):
        for lock in (
            cache.parent / ".cargo-build-lock",
            session / "release/.cargo-lock",
        ):
            with lock.open("rb") as handle:
                with pytest.raises(BlockingIOError):
                    fcntl.flock(handle.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
            observed.append(lock)
        return original(path, *args, **kwargs)

    monkeypatch.setattr(dg, "delete_path", check_locks)
    _incremental_plan(
        completed_incremental,
        apply=True,
        expected_inventory_sha256=plan["inventory_sha256"],
    )
    assert len(observed) == 2 and not cache.exists()


def _superseded_fixture(tmp_path: Path):
    """A live checkout whose target and build control hold the replaced layout.

    Returns the artifact root, its environment, the entries the GC must
    retire and the entries it must keep.
    """
    ext, projects, env = _checkout_family(tmp_path)
    checkout = projects / "alpha"
    checkout.mkdir()
    roots = _checkout_state(ext, checkout)
    checkout_state.stamp_checkout_state(checkout, env)
    target, control = roots["cargo-target"], roots["build-control"]
    digest, sha = "a" * 64, "b" * 64

    def write(path: Path, data: bytes = b"x") -> Path:
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)
        return path

    native = target / "dev-fast" / ".molt-native-generations"
    write(native / digest / "dev-fast" / "libmolt_runtime.stdlib_micro.a")
    receipt = write(
        target / "dev-fast" / "libmolt_runtime.stdlib_micro.a.generation.json"
    )
    backend = target / "release" / ".molt-backend-generations"
    write(backend / "molt-backend.native_backend" / sha / "molt-backend.native_backend")
    triple = target / "aarch64-apple-darwin" / "dev-fast" / ".molt-native-generations"
    write(triple / digest / "dev-fast" / "libmolt_runtime.stdlib_full.a")
    write(triple.parent / "libmolt_runtime.stdlib_full.a.generation.json")
    probes = control / "backend_probe_validations"
    write(probes / "molt-backend.native_backend.release.0123456789abcdef.json")
    cargo_receipt = write(
        control
        / "backend_fingerprints"
        / "molt-backend.release.0123456789abcdef.fingerprint"
    )
    retire = [
        receipt,
        native,
        backend,
        triple.parent / "libmolt_runtime.stdlib_full.a.generation.json",
        triple,
        cargo_receipt,
        probes,
    ]
    keep = [
        write(target / "dev-fast" / "libmolt_runtime.a"),
        write(target / "dev-fast" / "deps" / "molt_runtime-1.rlib"),
        write(target / "molt-runtime-wasm" / "molt_runtime.generation.json"),
        # The WASM pair's receipt name, beside a replaced generation directory.
        write(target / "dev-fast" / "molt_runtime.generation.json"),
        write(
            control
            / "backend_fingerprints"
            / "molt-backend.native_backend.release.0123456789abcdef.fingerprint"
        ),
        write(control / "runtime_fingerprints" / "runtime.fingerprint"),
    ]
    # A replaced entry written within the protection window stays this pass.
    recent = target / "release-fast" / ".molt-native-generations"
    write(recent / digest / "x")
    keep.append(recent)
    # Everything is idle except the recent entry, so only the frozen names
    # tell a replaced entry from a live one.
    old = time.time() - 3 * HOUR
    for path in (*retire, *keep[:-1]):
        for entry in (path, *(path.rglob("*") if path.is_dir() else ())):
            os.utime(entry, (old, old))
    return ext, env, target, retire, keep


def test_the_gc_retires_the_replaced_per_target_layout_inside_live_roots(tmp_path):
    """Design 56, 2.8: the product store replaced the per-target generations.

    The daily GC removes the replaced entries from roots that stay live, and
    nothing else: Cargo's outputs, the WASM pair, identity memos, and a
    replaced entry used within the protection window stay.
    """
    ext, env, target, retire, keep = _superseded_fixture(tmp_path)
    now = time.time()
    dry = dg.gc(
        root=ext, config=_cfg(), env=env, now_fn=lambda: now, apply=False, log=False
    )
    assert {row["path"] for row in dry.reclaimed} == {str(p) for p in retire}
    assert all(path.exists() for path in retire)

    result = _gc(ext, env, now)

    reclaimed = {row["path"] for row in result.reclaimed}
    assert reclaimed == {str(path) for path in retire}
    assert {row["kind"] for row in result.reclaimed} == {"superseded-layout"}
    assert not result.errors
    assert not any(path.exists() for path in retire)
    assert all(path.exists() for path in keep)
    assert target.is_dir()
    assert _gc(ext, env, now).reclaimed == []


def test_a_build_using_the_root_keeps_its_replaced_layout(tmp_path):
    """Old code in a checkout that has not taken the change may still read it.

    A managed build holds its target's use for its whole run, and raw Cargo
    holds a profile lock; either keeps every entry of that root.
    """
    ext, env, target, retire, _keep = _superseded_fixture(tmp_path)
    now = time.time()
    with checkout_state.checkout_state_use(((target, None),)):
        result = _gc(ext, env, now)
    target_entries = [path for path in retire if path.is_relative_to(target)]
    assert all(path.exists() for path in target_entries)
    assert {"path": str(target), "reason": "state-in-use"} in result.skipped
    if os.name == "nt":
        return
    import fcntl

    with open(target / "dev-fast" / ".cargo-lock", "a+b") as lock:
        fcntl.flock(lock.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
        result = _gc(ext, env, now)
    assert all(path.exists() for path in target_entries)
    assert {"path": str(target), "reason": "lock-held"} in result.skipped


def test_only_the_frozen_layout_names_pass_the_layout_choke_point(tmp_path):
    ext, env, target, retire, keep = _superseded_fixture(tmp_path)
    owner = ext.resolve()
    for path in retire:
        root = target if path.is_relative_to(target) else path.parent
        if root != target:
            root = next(p for p in path.parents if p.parent.name == "build-control")
        kind = "cargo-target" if root == target else "build-control"
        dg.assert_safe_to_retire_layout(path, root, owner, kind)
    # The last kept entry is a replaced one used within the window: its name
    # passes, and only the idle rule keeps it.
    for path in keep[:-1]:
        with pytest.raises(ValueError):
            dg.assert_safe_to_retire_layout(path, target, owner, "cargo-target")
    with pytest.raises(ValueError, match="allow-set"):
        dg.assert_safe_to_retire_layout(retire[0], target.parent, owner, "cargo-target")


def test_a_miscomputed_layout_entry_never_deletes_outside_its_root(
    tmp_path, monkeypatch
):
    """The layout choke point holds even if the entry list were wrong."""
    ext, env, target, _retire, _keep = _superseded_fixture(tmp_path)
    stranger = target.parent / "not-a-layout-entry"
    stranger.write_bytes(b"live data beside the target")
    old = time.time() - 3 * HOUR
    os.utime(stranger, (old, old))
    listed = dg.superseded_layout_paths

    def wrong(root, kind):
        found = listed(root, kind)
        return [stranger, *found] if Path(root) == target else found

    monkeypatch.setattr(dg, "superseded_layout_paths", wrong)
    result = _gc(ext, env, time.time())
    assert stranger.exists()
    assert any("outside its root" in error for error in result.errors)


def test_each_same_second_collection_log_survives(tmp_path, monkeypatch):
    from tests.process_guard_common import ModuleView

    monkeypatch.setattr(
        dg, "time", ModuleView(dg.time, strftime=lambda *_args: "20261027T043000")
    )
    results = [
        dg.ReclaimResult(
            operation="gc",
            root=str(tmp_path),
            triggered=True,
            free_before=10,
            free_after=20,
            reclaimed=[{"path": "first", "kind": "lane"}],
        ),
        dg.ReclaimResult(
            operation="pressure",
            root=str(tmp_path),
            triggered=False,
            free_before=20,
            free_after=20,
        ),
        dg.ReclaimResult(
            operation="gc",
            root=str(tmp_path),
            triggered=True,
            free_before=20,
            free_after=30,
            reclaimed=[{"path": "second", "kind": "lane"}],
        ),
    ]
    paths = []
    for result in results:
        path = dg._write_log(tmp_path, result)
        assert path is not None
        paths.append(path)
    assert len(set(paths)) == 3
    records = [json.loads(path.read_text(encoding="utf-8")) for path in paths]
    assert [record["operation"] for record in records] == ["gc", "pressure", "gc"]
    assert [record["schema_version"] for record in records] == [3, 3, 3]
    assert records[0]["reclaimed"] == [{"path": "first", "kind": "lane"}]
    assert records[1]["triggered"] is False
    assert records[2]["reclaimed"] == [{"path": "second", "kind": "lane"}]


class _ElapsedClock:
    def __init__(self):
        self.value = 100.0

    def __call__(self):
        return self.value

    def advance(self, seconds):
        self.value += seconds


@pytest.mark.parametrize("denied", [False, True])
def test_pressure_result_attributes_independent_phase_and_delete_time(
    tmp_path, monkeypatch, denied
):
    from tests.process_guard_common import ModuleView

    now = 2_000_000.0
    stale = tmp_path / "target" / "sessions" / "timed-root"
    size = _make_dir(stale, size_bytes=40 * _GB, age_s=100_000, now=now)
    volume = _SimulatedVolume(start_free=10 * _GB, sized={stale: size})
    clock = _ElapsedClock()
    monkeypatch.setattr(dg, "time", ModuleView(dg.time, monotonic=clock))
    discover = dg.discover_candidates
    plan = dg.plan_reclaim
    remove = dg.delete_path

    def delayed_discovery(*args, **kwargs):
        clock.advance(2.0)
        return discover(*args, **kwargs)

    def delayed_plan(*args, **kwargs):
        if kwargs["free_bytes"] == 10 * _GB:
            clock.advance(3.0)
        return plan(*args, **kwargs)

    def delayed_delete(path, *args, **kwargs):
        clock.advance(7.0)
        if denied:
            return False, "fixture-denied"
        return remove(path, *args, **kwargs)

    monkeypatch.setattr(dg, "discover_candidates", delayed_discovery)
    monkeypatch.setattr(dg, "plan_reclaim", delayed_plan)
    monkeypatch.setattr(dg, "delete_path", delayed_delete)
    result = dg.ensure_free(
        root=tmp_path,
        env={},
        config=_cfg(),
        now_fn=lambda: now,
        free_bytes_fn=volume,
        log=False,
    )
    assert result.operation == "pressure"
    assert result.elapsed_s == 12.0
    assert result.phase_elapsed_s == {
        "setup": 0.0,
        "retired-roots": 0.0,
        "cargo-targets": 0.0,
        "discovery": 2.0,
        "planning": 3.0,
        "retirement": 7.0,
    }
    assert result.deletion_elapsed_s == {str(stale.resolve()): 7.0}
    if denied:
        assert stale.is_dir()
        assert result.reclaimed == []
        assert result.errors == [f"{stale.resolve()}: fixture-denied"]
    else:
        assert not stale.exists()
        assert _reclaimed(result) == {str(stale.resolve())}
        assert result.errors == []


@pytest.mark.parametrize(
    "operation", ["gc", "checkout-retirement", "superseded-layouts"]
)
def test_all_retirement_consumers_measure_actual_deletions(
    tmp_path, monkeypatch, operation
):
    from tests.process_guard_common import ModuleView

    checkout = None
    if operation == "superseded-layouts":
        ext, env, _target, expected, keep = _superseded_fixture(tmp_path)
    else:
        ext, projects, env = _checkout_family(tmp_path)
        checkout = projects / "gone"
        checkout.mkdir()
        roots = _checkout_state(ext, checkout)
        checkout_state.stamp_checkout_state(checkout, env)
        checkout.rmdir()
        _last_used(roots.values(), 3 * HOUR, time.time())
        expected = list(roots.values())
        keep = []
    clock = _ElapsedClock()
    remove = dg.delete_path
    monkeypatch.setattr(dg, "time", ModuleView(dg.time, monotonic=clock))

    def delayed_delete(path, *args, **kwargs):
        clock.advance(2.0)
        return remove(path, *args, **kwargs)

    monkeypatch.setattr(dg, "delete_path", delayed_delete)
    if operation == "checkout-retirement":
        assert checkout is not None
        result = dg.reclaim_checkout_state(checkout, root=ext, env=env)
    else:
        result = _gc(ext, env, time.time())
    assert _reclaimed(result) == _resolved(expected)
    assert result.deletion_elapsed_s == {str(path.resolve()): 2.0 for path in expected}
    assert result.elapsed_s == 2.0 * len(expected)
    # Cargo targets retire in their own phase, through the artifact collector.
    phases = (
        ("superseded-layouts",)
        if operation == "superseded-layouts"
        else ("cargo-targets", "retirement")
    )
    assert sum(result.phase_elapsed_s.get(p, 0.0) for p in phases) == result.elapsed_s
    assert result.operation == (
        "gc" if operation == "superseded-layouts" else operation
    )
    assert not any(path.exists() for path in expected)
    assert all(path.exists() for path in keep)


@pytest.mark.parametrize("primary_failure", [False, True])
def test_daily_completion_stamp_failure_preserves_collection_error(
    tmp_path, monkeypatch, primary_failure
):
    from molt.file_locks import _release_file_lock, _try_acquire_file_lock
    from tests.process_guard_common import ModuleView

    root = tmp_path / "artifacts"
    root.mkdir()

    def stamp_failure(*_args, **_kwargs):
        raise OSError("completion stamp fixture")

    expected = RuntimeError if primary_failure else OSError
    message = "collector fixture" if primary_failure else "completion stamp fixture"
    with pytest.raises(expected, match=message) as error:
        with checkout_state.checkout_state_gc(root) as admitted:
            assert admitted
            monkeypatch.setattr(
                checkout_state, "os", ModuleView(os, utime=stamp_failure)
            )
            if primary_failure:
                raise RuntimeError("collector fixture")
    if primary_failure:
        assert any("completion stamp fixture" in note for note in error.value.__notes__)
    handle = _try_acquire_file_lock(root.joinpath(*checkout_state._GC_LOCK))
    assert handle is not None, "stamp failure retained daily ownership"
    _release_file_lock(handle)


@pytest.mark.parametrize("failure", [False, True])
def test_due_collection_owns_real_admission_until_result_or_exception(
    tmp_path, monkeypatch, failure
):
    root = tmp_path / "artifacts"
    root.mkdir()
    expected = [
        dg.ReclaimResult(
            operation="gc",
            root=str(root),
            triggered=True,
            free_before=0,
            free_after=0,
            errors=["retained fixture error"],
        )
    ]
    called = []

    def collect(*, root, env):
        called.append(root)
        assert env == {"fixture": "selected"}
        stamp = root.joinpath(*checkout_state.GC_STAMP)
        assert stamp.is_file() and not checkout_state.checkout_state_gc_due(root)
        # Make the stamp due while the collection is still inside its lock.
        # An implementation releasing admission before collection admits this.
        os.utime(stamp, (1, 1))
        with checkout_state.checkout_state_gc(root) as contender:
            assert contender is False
        if failure:
            raise RuntimeError("collection fixture failed")
        return expected

    monkeypatch.setattr(dg, "collect", collect)
    if failure:
        with pytest.raises(RuntimeError, match="collection fixture failed"):
            dg.collect_due(root=root, env={"fixture": "selected"})
    else:
        assert dg.collect_due(root=root, env={"fixture": "selected"}) is expected
    assert called == [root.resolve()]
    # Completion advances cadence even after a collection spans the interval
    # or raises. A contended no-op cannot permanently consume this generation.
    assert not checkout_state.checkout_state_gc_due(root)
    os.utime(root.joinpath(*checkout_state.GC_STAMP), (1, 1))
    # The context has closed before returning or propagating the exception.
    with checkout_state.checkout_state_gc(root) as admitted:
        assert admitted is True
    assert dg.collect_due(root=root, env={"fixture": "selected"}) == []


def test_historical_retirement_decoder_binds_the_exact_payload(tmp_path):
    from molt import checkout_state as cs

    root = tmp_path / "payload"
    root.mkdir()
    (root / "evidence.bin").write_bytes(b"historical payload")
    historical = _historical_retirement(
        root, tmp_path, reason="test", owner="owner", kind="scratch"
    )
    decoded = cs.read_soft_retirement(historical.record_path, tmp_path)
    assert decoded is not None
    assert decoded.path == historical.path and decoded.original == root
    assert decoded.kind == "scratch"
    # Custody remains decodable after payload removal, without referring to
    # a restored source as the retired generation.
    historical.path.rename(root)
    assert cs.read_soft_retirement(historical.record_path, tmp_path) == decoded
    assert decoded.path != root and not decoded.path.exists()
    assert (root / "evidence.bin").read_bytes() == b"historical payload"


@pytest.mark.parametrize(
    "field,value",
    [
        ("kind", "unknown"),
        ("schema", "untrusted"),
        ("original_path", "/outside-owner"),
        ("retired_at", -1),
    ],
)
def test_historical_retirement_decoder_rejects_changed_custody(tmp_path, field, value):
    from molt import checkout_state as cs

    root = tmp_path / "payload"
    root.mkdir()
    (root / "keep").write_bytes(b"retain unknown state")
    historical = _historical_retirement(
        root, tmp_path, reason="test", owner="owner", kind="scratch"
    )
    payload = json.loads(historical.record_path.read_text(encoding="utf-8"))
    payload[field] = value
    historical.record_path.write_text(json.dumps(payload), encoding="utf-8")
    assert cs.read_soft_retirement(historical.record_path, tmp_path) is None
    assert (historical.path / "keep").read_bytes() == b"retain unknown state"


@pytest.mark.parametrize("protection", ["none", "path", "lock"])
@pytest.mark.parametrize("sealed", [False, True])
def test_historical_retirements_use_live_custody_without_new_grace(
    tmp_path, protection, sealed
):
    from molt.file_locks import _try_acquire_file_lock, _release_file_lock

    now = 1_800_000_000.0
    roots = []
    for name, age in [("young", 7 * DAY - 1), ("old", 7 * DAY + 1)]:
        root = tmp_path / name
        root.mkdir()
        (root / "value").write_bytes(b"data older than retirement")
        if sealed:
            from molt.python_environment_location import seal_environment_installation

            library = root / "lib" / "site-packages"
            library.mkdir(parents=True)
            (library / "module.py").write_bytes(b"VALUE = 529\n")
            seal_environment_installation(root)
        os.utime(root / "value", (now - 100 * DAY,) * 2)
        roots.append(
            _historical_retirement(
                root,
                tmp_path,
                reason="test",
                owner="owner",
                now=now - age,
                kind="scratch",
            )
        )
    young, old = roots
    environment = (
        {"CARGO_TARGET_DIR": str(old.path / "value")} if protection == "path" else {}
    )
    handle = None
    if protection == "lock":
        handle = _try_acquire_file_lock(old.path / ".cargo-lock")
        assert handle is not None
    try:
        result = _gc(tmp_path, environment, now)
        assert not young.path.exists() and not young.record_path.exists()
        assert old.path.exists() is (protection != "none")
        assert old.record_path.exists() is (protection != "none")
        assert (str(old.path) in _reclaimed(result)) is (protection == "none")
    finally:
        if handle is not None:
            _release_file_lock(handle)


def test_historical_regenerable_retirement_has_no_new_delay(tmp_path):
    root = tmp_path / "payload"
    root.mkdir()
    now = 1_800_000_000.0
    historical = _historical_retirement(
        root, tmp_path, reason="test", owner="owner", now=now - 1, kind="scratch"
    )
    _gc(tmp_path, {}, now)
    assert not historical.path.exists() and not historical.record_path.exists()


def test_pressure_physically_deletes_regenerable_state_without_retaining_a_copy(
    tmp_path,
):
    """A vanished source is insufficient: no renamed payload may remain."""
    now = 1_800_000_000.0
    root = tmp_path / "target/sessions/idle"
    _make_dir(root, size_bytes=4096, age_s=100_000, now=now)
    result = dg.ensure_free(
        root=tmp_path,
        env={},
        config=_cfg(),
        now_fn=lambda: now,
        free_bytes_fn=lambda: 10 * _GB,
        log=False,
    )
    assert not result.errors
    assert not root.exists()
    assert not list(tmp_path.rglob("artifact.bin")), (
        "renaming does not reclaim the payload"
    )


def test_pressure_reclaims_known_retired_payload_before_active_state(tmp_path):

    now = 1_800_000_000.0
    root = tmp_path / "target/sessions/previously-retired"
    _make_dir(root, size_bytes=4096, age_s=100_000, now=now)
    historical = _historical_retirement(
        root,
        tmp_path,
        reason="pressure",
        owner=str(tmp_path),
        kind="cargo-target",
        now=now - HOUR,
    )
    result = dg.ensure_free(
        root=tmp_path,
        env={},
        config=_cfg(),
        now_fn=lambda: now,
        free_bytes_fn=lambda: 10 * _GB,
        log=False,
    )
    assert not result.errors
    assert not historical.path.exists(), "pressure must reach the retired backlog"
    assert not historical.record_path.exists()


@pytest.mark.parametrize("protection", ["path", "native-lock", "unknown", "evidence"])
def test_backlog_cleanup_keeps_busy_or_unproven_state(tmp_path, protection):
    from contextlib import ExitStack
    from molt.file_locks import _try_acquire_file_lock, _release_file_lock

    now = 1_800_000_000.0
    protected = tmp_path / "target/sessions/protected"
    eligible = tmp_path / "target/sessions/eligible"
    for root in (protected, eligible):
        _make_dir(root, size_bytes=4096, age_s=100_000, now=now)
    held = _historical_retirement(
        protected,
        tmp_path,
        reason="pressure",
        owner=str(tmp_path),
        kind="diagnostics" if protection == "evidence" else "cargo-target",
        now=now - HOUR,
    )
    disposable = _historical_retirement(
        eligible,
        tmp_path,
        reason="pressure",
        owner=str(tmp_path),
        kind="cargo-target",
        now=now - HOUR,
    )
    if protection == "unknown":
        value = json.loads(held.record_path.read_text(encoding="utf-8"))
        value["kind"] = "unregistered"
        held.record_path.write_text(json.dumps(value), encoding="utf-8")
    env = {"CARGO_TARGET_DIR": str(held.path)} if protection == "path" else {}
    with ExitStack() as stack:
        if protection == "native-lock":
            handle = _try_acquire_file_lock(held.path / ".cargo-lock")
            assert handle is not None
            stack.callback(_release_file_lock, handle)
        result = dg.reclaim_retired(
            root=tmp_path, env=env, apply=True, now_fn=lambda: now, log=False
        )
    assert not result.errors
    assert held.path.is_dir() and held.record_path.is_file()
    assert (held.path / "artifact.bin").read_bytes() == bytes(4096)
    assert any(
        row["path"] in {str(held.path), str(held.record_path)} for row in result.skipped
    )
    assert not disposable.path.exists() and not disposable.record_path.exists()


@pytest.mark.parametrize("indirection", ["payload", "date", "retired"])
def test_backlog_never_follows_an_indirect_retirement(tmp_path, indirection):
    """A link at any retirement component keeps the bytes it reaches."""
    now = 1_800_000_000.0
    artifact, outside = tmp_path / "artifact", tmp_path / "outside"
    root = artifact / "target/sessions/linked"
    _make_dir(root, size_bytes=4096, age_s=100_000, now=now)
    historical = _historical_retirement(
        root,
        artifact,
        reason="pressure",
        owner=str(artifact),
        kind="cargo-target",
        now=now - HOUR,
    )
    component = {
        "payload": historical.path,
        "date": historical.path.parent,
        "retired": artifact / "retired",
    }[indirection]
    moved = outside / component.name
    outside.mkdir()
    component.rename(moved)
    component.symlink_to(moved, target_is_directory=True)
    before = {
        str(path): path.read_bytes() for path in outside.rglob("*") if path.is_file()
    }
    assert any(name.endswith("artifact.bin") for name in before)
    result = dg.reclaim_retired(
        root=artifact, env={}, apply=True, now_fn=lambda: now, log=False
    )
    assert before == {
        str(path): path.read_bytes() for path in outside.rglob("*") if path.is_file()
    }
    assert component.is_symlink() and not result.reclaimed
    assert any(row["reason"] == "unproven-retirement" for row in result.skipped)


def test_backlog_refuses_a_mounted_retired_payload_before_deleting(
    tmp_path, monkeypatch
):
    from molt import filesystem_mounts

    now = 1_800_000_000.0
    root = tmp_path / "target/sessions/mounted"
    guest = root / "guest"
    guest.mkdir(parents=True)
    (guest / "external-data").write_bytes(b"another filesystem")
    os.utime(guest, (now - 100_000,) * 2)
    _make_dir(root, size_bytes=4096, age_s=100_000, now=now)
    historical = _historical_retirement(
        root,
        tmp_path,
        reason="pressure",
        owner=str(tmp_path),
        kind="cargo-target",
        now=now - HOUR,
    )
    mounted = historical.path / "guest"
    monkeypatch.setattr(
        filesystem_mounts, "_mount_points", lambda: (str(mounted.resolve()),)
    )
    result = dg.reclaim_retired(
        root=tmp_path, env={}, apply=True, now_fn=lambda: now, log=False
    )
    assert (mounted / "external-data").read_bytes() == b"another filesystem"
    assert (historical.path / "artifact.bin").read_bytes() == bytes(4096)
    assert historical.record_path.is_file() and not result.reclaimed
    assert any("mounted filesystem" in error for error in result.errors)


def test_backlog_dry_run_and_bounded_passes_resume_past_unknown_state(tmp_path):
    now = 1_800_000_000.0
    historical = []
    for name in ("first", "second"):
        root = tmp_path / "target/sessions" / name
        _make_dir(root, size_bytes=4096, age_s=100_000, now=now)
        historical.append(
            _historical_retirement(
                root,
                tmp_path,
                reason="pressure",
                owner=str(tmp_path),
                kind="cargo-target",
                now=now - HOUR,
            )
        )
    unknown = historical[0].path.parent / "000-unproven"
    unknown.mkdir()
    (unknown / "keep").write_bytes(b"not classified")
    before = {
        str(path): path.read_bytes() for path in tmp_path.rglob("*") if path.is_file()
    }
    preview = dg.reclaim_retired(
        root=tmp_path, env={}, apply=False, now_fn=lambda: now, log=False
    )
    assert len(preview.reclaimed) == 2
    assert before == {
        str(path): path.read_bytes() for path in tmp_path.rglob("*") if path.is_file()
    }
    first = dg.reclaim_retired(
        root=tmp_path, env={}, apply=True, max_roots=1, now_fn=lambda: now, log=False
    )
    assert (
        first.reclaimed == [] and first.walk_rotation["retired-scratch"]["next_cursor"]
    )
    for _ in range(3):
        result = dg.reclaim_retired(
            root=tmp_path,
            env={},
            apply=True,
            max_roots=1,
            now_fn=lambda: now,
            log=False,
        )
        assert not result.errors
    assert all(
        not item.path.exists() and not item.record_path.exists() for item in historical
    )
    assert (unknown / "keep").read_bytes() == b"not classified"


def test_backlog_failure_is_resumable_without_recreating_a_payload(
    tmp_path, monkeypatch
):
    now = 1_800_000_000.0
    root = tmp_path / "target/sessions/retired"
    _make_dir(root, size_bytes=4096, age_s=100_000, now=now)
    historical = _historical_retirement(
        root,
        tmp_path,
        reason="pressure",
        owner=str(tmp_path),
        kind="cargo-target",
        now=now - HOUR,
    )
    with monkeypatch.context() as patch:
        patch.setattr(
            dg, "delete_path", lambda *_args, **_kwargs: (False, "fixture-denied")
        )
        failed = dg.reclaim_retired(
            root=tmp_path, env={}, apply=True, now_fn=lambda: now, log=False
        )
    assert failed.errors == [f"{historical.path}: fixture-denied"]
    assert (
        historical.path.exists()
        and historical.record_path.exists()
        and not root.exists()
    )
    retried = dg.reclaim_retired(
        root=tmp_path, env={}, apply=True, now_fn=lambda: now, log=False
    )
    assert (
        not retried.errors
        and not historical.path.exists()
        and not historical.record_path.exists()
    )


def test_backlog_finishes_interrupted_sidecar_unlink_without_deleting_replacements(
    tmp_path, monkeypatch
):
    from contextlib import contextmanager
    from molt import checkout_state as cs

    now = 1_800_000_000.0
    root = tmp_path / "target/sessions/retired"
    _make_dir(root, size_bytes=4096, age_s=100_000, now=now)
    historical = _historical_retirement(
        root,
        tmp_path,
        reason="pressure",
        owner=str(tmp_path),
        kind="cargo-target",
        now=now - HOUR,
    )
    unlink = Path.unlink

    def interrupted_unlink(path, *args, **kwargs):
        if path == historical.record_path:
            raise PermissionError("fixture-sidecar-unlink-interrupted")
        return unlink(path, *args, **kwargs)

    with monkeypatch.context() as patch:
        patch.setattr(Path, "unlink", interrupted_unlink)
        interrupted = dg.reclaim_retired(
            root=tmp_path, env={}, apply=True, now_fn=lambda: now, log=False
        )
    assert len(interrupted.errors) == 1
    assert "fixture-sidecar-unlink-interrupted" in interrupted.errors[0]
    assert not historical.path.exists() and historical.record_path.is_file()
    # A new original generation is independent of leftover retirement metadata.
    root.mkdir()
    (root / "replacement").write_bytes(b"current source generation")
    acquire = cs.checkout_state_retirement

    @contextmanager
    def replacement_at_lease(*args, **kwargs):
        with acquire(*args, **kwargs) as exclusive:
            historical.path.mkdir()
            (historical.path / "replacement").write_bytes(
                b"new retired-path generation"
            )
            yield exclusive

    with monkeypatch.context() as patch:
        patch.setattr(cs, "checkout_state_retirement", replacement_at_lease)
        changed = dg.reclaim_retired(
            root=tmp_path, env={}, apply=True, now_fn=lambda: now, log=False
        )
    assert changed.reclaimed == [] and not changed.errors
    assert changed.skipped == [
        {"path": str(historical.path), "reason": "retirement-custody-changed"}
    ]
    assert (
        historical.path / "replacement"
    ).read_bytes() == b"new retired-path generation"
    # Move the new generation out of this retired address before resuming.
    saved = tmp_path / "replacement-kept"
    historical.path.rename(saved)

    def no_payload_deletion(*_args, **_kwargs):
        pytest.fail("metadata-only resumption must not invoke recursive deletion")

    monkeypatch.setattr(dg, "delete_path", no_payload_deletion)
    resumed = dg.reclaim_retired(
        root=tmp_path, env={}, apply=True, now_fn=lambda: now, log=False
    )
    assert not resumed.errors and not historical.record_path.exists()
    assert not historical.path.exists()
    assert resumed.reclaimed == [
        {
            "path": str(historical.record_path),
            "kind": "cargo-target",
            "provenance": "historical-retirement-metadata",
        }
    ]
    assert (root / "replacement").read_bytes() == b"current source generation"
    assert (saved / "replacement").read_bytes() == b"new retired-path generation"


def test_backlog_rechecks_payload_identity_under_exclusive_custody(
    tmp_path, monkeypatch
):
    from contextlib import contextmanager
    from molt import checkout_state as cs

    now = 1_800_000_000.0
    root = tmp_path / "target/sessions/retired"
    _make_dir(root, size_bytes=4096, age_s=100_000, now=now)
    historical = _historical_retirement(
        root,
        tmp_path,
        reason="pressure",
        owner=str(tmp_path),
        kind="cargo-target",
        now=now - HOUR,
    )
    saved = historical.path.with_name("preserved-original")

    @contextmanager
    def replace_at_lease(*_args, **_kwargs):
        historical.path.rename(saved)
        historical.path.mkdir()
        (historical.path / "replacement").write_bytes(b"not the admitted generation")
        yield True

    monkeypatch.setattr(cs, "checkout_state_retirement", replace_at_lease)
    result = dg.reclaim_retired(
        root=tmp_path, env={}, apply=True, now_fn=lambda: now, log=False
    )
    assert not result.errors and result.reclaimed == []
    assert result.skipped == [
        {"path": str(historical.path), "reason": "retirement-custody-changed"}
    ]
    assert (saved / "artifact.bin").exists()
    assert (
        historical.path / "replacement"
    ).read_bytes() == b"not the admitted generation"


def test_backlog_cli_requires_apply_and_reports_real_capacity(tmp_path, capsys):
    now = time.time()
    root = tmp_path / "target/sessions/retired"
    _make_dir(root, size_bytes=4096, age_s=100_000, now=now)
    historical = _historical_retirement(
        root,
        tmp_path,
        reason="pressure",
        owner=str(tmp_path),
        kind="cargo-target",
        now=now - HOUR,
    )
    arguments = ["--root", str(tmp_path), "--reclaim-retired", "--json"]
    assert dg.main([*arguments, "--dry-run"]) == 0
    preview = json.loads(capsys.readouterr().out)
    assert (
        preview["mode"] == "dry-run"
        and preview["reclaimed_bytes"] == preview["free_after"] - preview["free_before"]
    )
    assert historical.path.exists() and historical.record_path.exists()
    assert dg.main([*arguments, "--apply"]) == 0
    applied = json.loads(capsys.readouterr().out)
    assert applied["mode"] == "apply" and applied["schema_version"] == 3
    assert not historical.path.exists() and not historical.record_path.exists()


def test_regenerable_provider_reclamation_removes_only_finished_use_metadata(tmp_path):
    from molt.checkout_state import (
        materialize_provider_cache,
        _state_metadata_root,
        checkout_state_use,
    )
    from tools.molt_dev_storage import retire_regenerable

    root = tmp_path / ".ruff-cache"
    materialize_provider_cache(root, kind="ruff-cache")
    (root / "entry").write_bytes(b"regenerable cache")
    metadata = _state_metadata_root(root)
    now = time.time()
    for entry in (root, root / "entry", *metadata.iterdir()):
        os.utime(entry, (now - 40 * DAY,) * 2)
    with checkout_state_use(((root, None),), publish=False):
        busy = retire_regenerable([root], kind="ruff-cache", now=now, apply=True)
        assert busy[0]["action"] == "state-in-use"
        assert root.exists() and metadata.is_dir()
    retired = retire_regenerable([root], kind="ruff-cache", now=now, apply=True)
    assert retired[0]["action"] == "retire"
    assert not root.exists() and not metadata.exists()


# HF-435 item 1 shares checkout-state ownership and physical reclamation. These
# filesystem oracles also kill removal of each policy gate independently.
def _age_scratch_tree(root: Path, moment: float) -> None:
    for path in [*root.rglob("*"), root]:
        os.utime(path, (moment, moment), follow_symlinks=False)


def test_scratch_constructor_binds_one_lane_and_throttles_metadata(
    tmp_path, monkeypatch
):
    import hashlib
    from molt import checkout_state as cs
    from tests.process_guard_common import ModuleView, current_thread_only

    ext, projects, _ = _checkout_family(tmp_path)
    owner = projects / "lane"
    owner.mkdir()
    now = [2_000_000_000.0]
    monkeypatch.setattr(
        cs,
        "time",
        ModuleView(cs.time, time=current_thread_only(lambda: now[0], cs.time.time)),
    )
    publications = []
    write = cs.write_exact

    def observe_record(path, *args, **kwargs):
        if path.parent.parent == ext / "tmp" and path.name == cs.OWNER_RECORD:
            publications.append(path)
        return write(path, *args, **kwargs)

    monkeypatch.setattr(cs, "write_exact", observe_record)
    selected = cs.scratch_state_root(ext / "tmp", owner=owner, create=False)
    digest = hashlib.sha256(
        os.path.normcase(str(owner.resolve())).encode()
    ).hexdigest()[:12]
    assert selected == ext / "tmp" / ("scratch-" + digest)
    assert not selected.exists()
    root = cs.scratch_state_root(ext / "tmp", owner=owner)
    record = root / cs.OWNER_RECORD
    assert json.loads(record.read_bytes()) == {
        "schema": cs.SCHEMA,
        "owner": str(owner.resolve()),
        "kind": "scratch",
    }
    assert cs.bound_checkout_owner(root, ext) == cs.CheckoutOwner(
        owner.resolve(), "scratch"
    )
    signature = (record.stat().st_ino, record.stat().st_mtime_ns, record.read_bytes())
    stamp = root / cs.LAST_USE_STAMP
    assert stamp.stat().st_mtime == now[0]
    now[0] += HOUR / 2
    assert cs.scratch_state_root(ext / "tmp", owner=owner) == root
    assert stamp.stat().st_mtime == now[0] - HOUR / 2
    now[0] += HOUR
    cs.scratch_state_root(ext / "tmp", owner=owner)
    assert stamp.stat().st_mtime == now[0]
    assert (
        record.stat().st_ino,
        record.stat().st_mtime_ns,
        record.read_bytes(),
    ) == signature
    assert publications == [record], "the owner record is published exactly once"
    other = projects / "other"
    other.mkdir()
    assert cs.scratch_state_root(ext / "tmp", owner=other) != root


@pytest.mark.parametrize("owner_gone", [False, True])
def test_scratch_used_survives_then_idle_or_orphaned_is_deleted(tmp_path, owner_gone):
    from molt import checkout_state as cs

    ext, projects, env = _checkout_family(tmp_path)
    owner = projects / "lane"
    owner.mkdir()
    root = cs.scratch_state_root(ext / "tmp", owner=owner)
    payload = root / "retained.txt"
    payload.write_bytes(b"delete only after proven idle")
    now = 2_000_000_000.0
    if owner_gone:
        owner.rmdir()
    _age_scratch_tree(root, now - HOUR)
    assert str(root) not in _reclaimed(_gc(ext, env, now))
    age = 2 * HOUR if owner_gone else 3 * DAY
    _age_scratch_tree(root, now - age)
    dry = dg.gc(root=ext, env=env, now_fn=lambda: now, apply=False, log=False)
    assert [row for row in dry.reclaimed if row["path"] == str(root)] == [
        {"path": str(root), "kind": "scratch"}
    ]
    assert payload.read_bytes() == b"delete only after proven idle"
    result = _gc(ext, env, now)
    assert not root.exists() and str(root) in _reclaimed(result)
    assert str(root) not in result.retirements
    assert not list(ext.glob("retired/*/*/retained.txt"))
    assert str(root) not in _reclaimed(_gc(ext, env, now + 1))


def test_untracked_scratch_uses_its_registered_limit_and_recursive_last_use(tmp_path):
    from molt import checkout_state as cs

    ext, _, env = _checkout_family(tmp_path)
    root = ext / "tmp" / "pre-constructor"
    nested = root / "nested" / "deep" / "file"
    nested.parent.mkdir(parents=True)
    nested.write_bytes(b"legacy payload")
    now = 2_000_000_000.0
    _age_scratch_tree(root, now - 3 * DAY + 1)
    assert str(root) not in _reclaimed(_gc(ext, env, now))
    _age_scratch_tree(root, now - 4 * DAY)
    os.utime(nested, (now - HOUR, now - HOUR))
    assert str(root) not in _reclaimed(_gc(ext, env, now))
    _age_scratch_tree(root, now - 4 * DAY)
    # The same registration owns the new and the pre-constructor limits.
    assert str(root) not in _reclaimed(_gc(ext, {**env, cs.SCRATCH_IDLE_ENV: "5"}, now))
    assert nested.read_bytes() == b"legacy payload"
    assert not (root / cs.OWNER_RECORD).exists(), "GC must never invent an owner"
    result = _gc(ext, env, now)
    assert str(root) in _reclaimed(result)
    assert not root.exists()
    assert str(root) not in result.retirements
    assert not list(ext.glob("retired/*/*/nested/deep/file")), (
        "regenerable legacy scratch must not retain a renamed payload"
    )


def test_scratch_rule_preserves_every_existing_control_container(tmp_path):
    from molt import checkout_state as cs

    ext, projects, env = _checkout_family(tmp_path)
    owner = projects / "lane"
    owner.mkdir()
    roots = _checkout_state(ext, owner)
    cs.stamp_checkout_state(owner, env)
    now = 2_000_000_000.0
    # Ten days selects scratch, but not the existing thirty-day checkout rule.
    for path in roots.values():
        _age_scratch_tree(path, now - 10 * DAY)
    protected = [ext / "tmp" / name for name in cs.scratch_control_names()]
    protected += [ext / "tmp/pt-abcdefgh", ext / "tmp/molt-backend-deadbeef"]
    for path in protected:
        path.mkdir(parents=True, exist_ok=True)
        _age_scratch_tree(path, now - 10 * DAY)
        assert cs.checkout_state_kind_of(path, ext) is None
    assert not _gc(ext, env, now).reclaimed
    assert all(path.is_dir() for path in [*roots.values(), *protected])


@pytest.mark.parametrize(
    "protection",
    [
        "path",
        "guard",
        "nested-guard",
        "keyed-guard",
        "cargo-lock",
        "lease-lock",
        "guard-scratch-lock",
        "use-lock",
    ],
)
def test_scratch_live_custody_keeps_an_old_root(tmp_path, protection):
    from contextlib import ExitStack
    from molt import checkout_state as cs
    from molt.file_locks import _try_acquire_file_lock, _release_file_lock

    ext, projects, env = _checkout_family(tmp_path)
    owner = projects / "lane"
    owner.mkdir()
    # Descendant locks and nested markers are walk observations, so they
    # protect a legacy root. A stamped root's users hold its use lock.
    walked = protection in {
        "nested-guard",
        "keyed-guard",
        "cargo-lock",
        "lease-lock",
        "guard-scratch-lock",
    }
    if walked:
        root = ext / "tmp" / "pre-constructor"
        root.mkdir(parents=True)
    else:
        root = cs.scratch_state_root(ext / "tmp", owner=owner)
    now = 2_000_000_000.0
    if protection == "path":
        env["MOLT_PROOF_SCRATCH_ROOT"] = str(root / "child")
    if protection == "keyed-guard":
        state = root / "memory_guard"
        markers = state / "active-v2" / "73"
        markers.mkdir(parents=True)
        (state / "active").touch()
        _guard_marker(
            markers, 73, "child_running", path=str(owner / "tools/memory_guard.py")
        )
    if protection in {"guard", "nested-guard"}:
        markers = (
            ext / "tmp" if protection == "guard" else root
        ) / "memory_guard/active"
        markers.mkdir(parents=True)
        _guard_marker(
            markers, 73, "child_running", path=str(owner / "tools/memory_guard.py")
        )
    with ExitStack() as stack:
        if protection in {"cargo-lock", "lease-lock", "guard-scratch-lock"}:
            lock = (
                root
                / "deep/nested/debug"
                / {
                    "cargo-lock": ".cargo-lock",
                    "lease-lock": "lease.lock",
                    "guard-scratch-lock": "lock",
                }[protection]
            )
            lock.parent.mkdir(parents=True)
            handle = _try_acquire_file_lock(lock)
            assert handle is not None
            stack.callback(_release_file_lock, handle)
        elif protection == "use-lock":
            stack.enter_context(cs.checkout_state_use(((root, None),), publish=False))
        _age_scratch_tree(root, now - 20 * DAY)
        dry = dg.gc(root=ext, env=env, now_fn=lambda: now, apply=False, log=False)
        if protection in {"guard", "nested-guard"}:
            assert dry.custody
            assert "--release" in dry.custody[-1]["records"][0]["release_command"]
        assert str(root) not in _reclaimed(dry)
        assert str(root) not in _reclaimed(_gc(ext, env, now))
        assert root.is_dir()


def test_scratch_inventory_exhaustion_or_error_never_authorizes_retirement(
    tmp_path, monkeypatch
):
    ext, _, env = _checkout_family(tmp_path)
    root = ext / "tmp" / "legacy"
    root.mkdir(parents=True)
    now = 2_000_000_000.0
    _age_scratch_tree(root, now - 4 * DAY)

    def incomplete(*_args):
        raise TimeoutError("scratch inventory budget exhausted")

    monkeypatch.setattr(dg, "_scratch_inventory", incomplete)
    result = _gc(ext, env, now)
    assert root.is_dir() and str(root) not in _reclaimed(result)
    assert {
        "path": str(root),
        "reason": "scratch inventory budget exhausted",
    } in result.skipped


class _WalkClock:
    """Monotonic time that advances one unit per reading on this thread.

    A walk reads the clock once per directory and once per entry, so its
    cost grows with the tree it walks, as real metadata walks do.
    """

    def __init__(self) -> None:
        self.now = 0.0

    def __call__(self) -> float:
        self.now += 1.0
        return self.now


def _walk_clock(monkeypatch, budget: float) -> _WalkClock:
    """Install one unit clock in the walk rotation and in every walker."""
    from molt import checkout_state as cs
    from tests.process_guard_common import ModuleView, current_thread_only
    from tools import coordination_records

    clock = _WalkClock()
    for module in (cs, dg, coordination_records):
        monkeypatch.setattr(
            module,
            "time",
            ModuleView(
                module.time,
                monotonic=current_thread_only(clock, module.time.monotonic),
            ),
        )
    monkeypatch.setattr(cs, "WALK_BUDGET_S", budget)
    return clock


def _legacy_scratch(root: Path, *, moment: float, recent: float | None = None) -> None:
    """A pre-constructor tree whose root mtime is old; ``recent`` dates one
    deep file, which only a complete walk can see."""
    for index in range(12):
        payload = root / f"part-{index % 3}" / f"file-{index}"
        payload.parent.mkdir(parents=True, exist_ok=True)
        payload.write_bytes(b"legacy payload %d" % index)
    _age_scratch_tree(root, moment)
    if recent is not None:
        os.utime(root / "part-0" / "file-0", (recent, recent))


def _tree_bytes(root: Path) -> int:
    return sum(
        (Path(parent) / name).lstat().st_size
        for parent, _, names in os.walk(root)
        for name in names
    )


def _assert_rotation_bound(
    monkeypatch,
    *,
    family: str,
    gc_root: Path,
    env: dict[str, str],
    now: float,
    roots: dict[str, Path],
    keys: dict[str, str],
    walk,
    make_recent,
    text_reads=lambda _name: 0,
    retired=None,
) -> dict[str, str]:
    """HF-528: entries a family visits first must not starve the rest.

    ``roots`` are idle entries of ``family`` and ``keys`` their rotation
    keys. The two entries visited first are made recent (``make_recent``),
    so every pass walks and keeps them; their walks and the third entry's
    first walk do not fit one budget. A fixed visiting order (main before
    HF-528) then never evaluates the idle entries. The persisted rotation
    retires every idle entry within ``min(L, 1 + 2 * C / budget)`` passes,
    with ``C`` from the walks' own costs under one unit clock: a kept entry
    is walked once, a retired one twice plus ``text_reads(name)`` clock
    reads. ``retired(name)`` observes an entry's retirement on disk (by
    default, its path is gone). Returns the applied passes' retirements.
    """
    from molt import checkout_state as cs

    if retired is None:

        def retired(name: str) -> bool:
            return not roots[name].exists()

    ordered = sorted(roots, key=keys.__getitem__)
    active, idle = ordered[:2], ordered[2:]
    for name in active:
        make_recent(name)
    clock = _walk_clock(monkeypatch, budget=float("inf"))
    walked = {}
    for name, root in roots.items():
        started = clock.now
        walk(root, float("inf"))
        walked[name] = clock.now - started + 2  # The rotation's own two reads.
    costs = {
        name: walked[name]
        if name in active
        else 2 * walked[name] + text_reads(name) + 2
        for name in roots
    }
    budget = walked[active[0]] + walked[active[1]] + walked[idle[0]] / 2
    monkeypatch.setattr(cs, "WALK_BUDGET_S", budget)
    total = sum(min(cost, budget) for cost in costs.values())
    bound = min(len(roots), 1 + int(2 * total // budget))
    retirements: dict[str, str] = {}

    def run_until_idle_gone(passes: int) -> int | None:
        for completed in range(1, passes + 1):
            result = dg.gc(
                root=gc_root, config=_cfg(), env=env, now_fn=lambda: now, log=False
            )
            assert not result.errors
            retirements.update(result.retirements)
            if all(retired(name) for name in idle):
                return completed
        return None

    # Mutation oracle: without the persisted cursor every pass starts over.
    original_publish = cs.WalkRotation.publish
    monkeypatch.setattr(cs.WalkRotation, "publish", lambda self: None)
    assert run_until_idle_gone(3 * bound) is None, "a fixed order starves the rest"
    assert not any(retired(name) for name in idle)
    monkeypatch.setattr(cs.WalkRotation, "publish", original_publish)
    record = gc_root.resolve().joinpath(*cs.WALK_ROTATION_RECORD)
    assert not record.exists()
    dry = dg.gc(
        root=gc_root, config=_cfg(), env=env, now_fn=lambda: now, apply=False, log=False
    )
    assert not record.exists(), "a dry run previews; it never moves the cursor"
    assert dry.walk_rotation[family]["deferred"] > 0
    passes = run_until_idle_gone(bound)
    assert passes is not None and passes <= bound
    assert not any(retired(name) for name in active), "kept entries stay"
    return retirements


@pytest.mark.usefixtures("admitted_build_capacity")
@pytest.mark.parametrize(
    "family", ["scratch", "retired-scratch", "integration-receipts"]
)
def test_every_legacy_scratch_walk_is_evaluated_within_the_rotation_bound(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, family: str
):
    now = 2_000_000_000.0
    roots: dict[str, Path] = {}
    keys: dict[str, str] = {}
    walk = dg._scratch_inventory
    if family == "integration-receipts":
        from tests.test_dx_run_context import _git

        main = tmp_path / "molt-src"
        main.mkdir()
        _git(main, "init", "-q")
        gc_root, env = tmp_path, {}
        walk = dg._receipt_inventory
    else:
        gc_root, _, env = _checkout_family(tmp_path)
    for index in range(8):
        name = f"entry-{index}"
        if family == "integration-receipts":
            root = main / f".git/molt-integrate/receipts/{name}.gates.d"
            _legacy_scratch(root, moment=now - 20 * DAY)
        else:
            root = gc_root / "tmp" / name
            _legacy_scratch(root, moment=now - (4 if family == "scratch" else 20) * DAY)
        roots[name], keys[name] = root, str(root)
        if family == "retired-scratch":
            retired = _historical_retirement(
                root,
                gc_root,
                reason="scratch",
                owner=str(gc_root),
                now=now - 8 * DAY,
                kind="scratch",
            )
            _age_scratch_tree(retired.path, now - 20 * DAY)
            roots[name], keys[name] = retired.path, str(retired.record_path)

    def make_recent(name: str) -> None:
        os.utime(roots[name] / "part-0" / "file-0", (now - HOUR, now - HOUR))

    retirements = _assert_rotation_bound(
        monkeypatch,
        family=family,
        gc_root=gc_root,
        env=env,
        now=now,
        roots=roots,
        keys=keys,
        walk=walk,
        make_recent=make_recent,
        retired=(lambda name: (roots[name] / "storage-index.json").is_file())
        if family == "integration-receipts"
        else None,
    )
    for name, root in roots.items():
        if family == "integration-receipts" and (root / "storage-index.json").is_file():
            import tarfile

            with tarfile.open(retirements[str(root)]) as archive:
                assert (
                    archive.extractfile("part-2/file-11").read() == b"legacy payload 11"
                )
        elif root.exists():
            assert (root / "part-0" / "file-0").read_bytes() == b"legacy payload 0"
        else:
            assert str(root) not in retirements, (
                "regenerable payload has no archive copy"
            )


def test_stamped_scratch_is_decided_by_its_stamp_without_a_walk(tmp_path, monkeypatch):
    """A constructor root's stamp decides it; nothing below it is listed.

    The idle root holds a deep write newer than its stamp. A walk would keep
    it as recent; the stamp-only decision selects it. No directory inside
    either stamped root is ever listed, so the decision is constant work.
    """
    from molt import checkout_state as cs
    from tests.process_guard_common import current_thread_only

    ext, projects, env = _checkout_family(tmp_path)
    roots = {}
    for name in ("idle", "used"):
        owner = projects / name
        owner.mkdir()
        roots[name] = root = cs.scratch_state_root(ext / "tmp", owner=owner)
        _legacy_scratch(root / "purpose", moment=0.0)
    now = 2_000_000_000.0
    legacy = ext / "tmp" / "pre-constructor"
    _legacy_scratch(legacy, moment=now - 4 * DAY)
    for root in roots.values():
        _age_scratch_tree(root, now - 4 * DAY)
    os.utime(roots["idle"] / "purpose/part-0/file-0", (now, now))
    used_stamp = roots["used"] / cs.LAST_USE_STAMP
    os.utime(used_stamp, (now - HOUR, now - HOUR))
    listed: list[Path] = []
    for name in ("scandir", "listdir"):
        real = getattr(os, name)

        def observe(path=".", *args, _real=real, **kwargs):
            if not isinstance(path, int):
                listed.append(Path(os.fsdecode(path)).absolute())
            return _real(path, *args, **kwargs)

        monkeypatch.setattr(os, name, current_thread_only(observe, real))

    def inside_stamped() -> list[Path]:
        return [
            path
            for path in listed
            for root in roots.values()
            if path == root or root in path.parents
        ]

    dry = dg.gc(
        root=ext, config=_cfg(), env=env, now_fn=lambda: now, apply=False, log=False
    )
    assert inside_stamped() == []
    assert {"path": str(roots["idle"]), "kind": "scratch"} in dry.reclaimed
    assert {
        "path": str(roots["used"]),
        "kind": "scratch",
        "reason": "recent-use",
    } in dry.skipped
    # A legacy root still needs its complete walk, which also sizes it.
    assert {
        "path": str(legacy),
        "kind": "scratch",
        "est_bytes": _tree_bytes(legacy),
    } in dry.reclaimed
    assert any(legacy in path.parents for path in listed)
    assert dry.walk_rotation["scratch"]["walks"] == 1
    result = _gc(ext, env, now)
    assert not roots["idle"].exists()
    assert str(roots["idle"]) not in result.retirements
    assert not any(
        roots["used"] == path or roots["used"] in path.parents
        for path in inside_stamped()
    )
    assert roots["used"].is_dir() and used_stamp.is_file()


@pytest.mark.parametrize("interrupted", ["first", "later", "recheck", "final"])
def test_an_incomplete_scratch_walk_never_authorizes_retirement(
    tmp_path, monkeypatch, capsys, interrupted
):
    """No partial walk retires: not a deferred walk, not an over-budget first
    walk, not an interrupted recheck, not a final deletion's walk."""
    from molt import checkout_state as cs

    ext, _, env = _checkout_family(tmp_path)
    now = 2_000_000_000.0
    first, later = ext / "tmp" / "a-first", ext / "tmp" / "b-later"
    for root in (first,) if interrupted == "final" else (first, later):
        _legacy_scratch(root, moment=now - 4 * DAY)
    watched = later if interrupted == "later" else first
    if interrupted == "final":
        retired = _historical_retirement(
            first,
            ext,
            reason="scratch",
            owner=str(ext),
            now=now - 8 * DAY,
            kind="scratch",
        )
        watched = retired.path
        _age_scratch_tree(watched, now - 20 * DAY)
    clock = _walk_clock(monkeypatch, budget=float("inf"))
    started = clock.now
    dg._scratch_inventory(watched, float("inf"))
    cost = clock.now - started + 1
    budget = {
        "first": cost / 2,  # The whole budget cannot finish the first walk.
        "later": 2 * cost + cost / 2,  # Both walks of the first, then a part.
        "recheck": cost + cost / 2,  # The plan walk, then a part of the recheck.
        "final": cost / 2,
    }[interrupted]
    monkeypatch.setattr(cs, "WALK_BUDGET_S", budget)
    payload = watched / "part-1" / "file-4"
    result = _gc(ext, env, now)
    assert str(watched) not in _reclaimed(result)
    assert str(watched) not in result.retirements
    assert payload.read_bytes() == b"legacy payload 4"
    reason = (
        "inventory-deferred"
        if interrupted == "later"
        else "inventory-exceeds-pass-budget"
    )
    assert reason in {
        row["reason"] for row in result.skipped if row["path"] == str(watched)
    }
    if interrupted == "later":
        assert str(first) in _reclaimed(result), "the completed walk reclaims"
        cursor = json.loads(ext.joinpath(*cs.WALK_ROTATION_RECORD).read_bytes())
        assert cursor["cursors"] == {"scratch": str(later)}
        dg._print_result(result, as_json=False)
        assert f"1 deferred, 0 over budget; cursor start -> {later}" in (
            capsys.readouterr().out
        )
    if interrupted == "final":
        assert retired.record_path.is_file(), "the retirement stays recoverable"


def test_scratch_activity_is_rechecked_under_exclusive_retirement(
    tmp_path, monkeypatch
):
    from contextlib import contextmanager
    from molt import checkout_state as cs

    ext, _, env = _checkout_family(tmp_path)
    root = ext / "tmp" / "legacy"
    deep = root / "nested/deep/file"
    deep.parent.mkdir(parents=True)
    deep.write_bytes(b"still used")
    now = 2_000_000_000.0
    _age_scratch_tree(root, now - 4 * DAY)
    original = cs.checkout_state_retirement

    @contextmanager
    def start_using(path, **kwargs):
        with original(path, **kwargs) as exclusive:
            if path == root:
                os.utime(deep, (now, now))
            yield exclusive

    monkeypatch.setattr(cs, "checkout_state_retirement", start_using)
    assert str(root) not in _reclaimed(_gc(ext, env, now))
    assert deep.read_bytes() == b"still used"


@pytest.mark.parametrize(
    "invalid", ["foreign-owner", "malformed-owner", "non-string-kind"]
)
def test_scratch_with_other_or_invalid_owner_metadata_is_kept(tmp_path, invalid):
    from molt import checkout_state as cs

    ext, _, env = _checkout_family(tmp_path)
    root = ext / "tmp/legacy"
    root.mkdir(parents=True)
    record = root / cs.OWNER_RECORD
    value = {"schema": cs.SCHEMA, "owner": str(tmp_path), "kind": "cargo-target"}
    if invalid == "non-string-kind":
        value["kind"] = []
    record.write_text(
        "not json" if invalid == "malformed-owner" else json.dumps(value),
        encoding="utf-8",
    )
    now = 2_000_000_000.0
    _age_scratch_tree(root, now - 40 * DAY)
    assert not _gc(ext, env, now).reclaimed
    assert record.is_file()


def test_scratch_constructor_rejects_rebound_owner_and_indirect_stamp(tmp_path):
    from molt import checkout_state as cs

    ext, projects, _ = _checkout_family(tmp_path)
    owner = projects / "lane"
    owner.mkdir()
    root = cs.scratch_state_root(ext / "tmp", owner=owner)
    record = root / cs.OWNER_RECORD
    original = record.read_bytes()
    _forge(record, owner=str(projects / "different-lane"))
    wrong = record.read_bytes()
    with pytest.raises(ValueError, match="scratch owner does not bind"):
        cs.scratch_state_root(ext / "tmp", owner=owner)
    assert record.read_bytes() == wrong
    record.write_bytes(original)
    stamp = root / cs.LAST_USE_STAMP
    stamp.unlink()
    external = tmp_path / "unrelated"
    external.write_text("preserve", encoding="utf-8")
    before = external.stat().st_mtime_ns
    stamp.symlink_to(external)
    with pytest.raises(ValueError):
        cs.scratch_state_root(ext / "tmp", owner=owner)
    assert (
        external.read_text(encoding="utf-8") == "preserve"
        and external.stat().st_mtime_ns == before
    )


def test_scratch_constructor_does_not_expose_an_unstampable_root(tmp_path, monkeypatch):
    from molt import checkout_state as cs
    from tests.process_guard_common import ModuleView

    ext, projects, _ = _checkout_family(tmp_path)
    owner = projects / "lane"
    owner.mkdir()
    original = os.utime

    def deny_stamp(path, *args, **kwargs):
        if Path(path).is_relative_to(ext) and Path(path).name == cs.LAST_USE_STAMP:
            raise PermissionError("cannot publish scratch use")
        return original(path, *args, **kwargs)

    monkeypatch.setattr(cs, "os", ModuleView(os, utime=deny_stamp))
    with pytest.raises(PermissionError, match="cannot publish scratch use"):
        cs.scratch_state_root(ext / "tmp", owner=owner)


def test_scratch_command_use_holds_only_its_declared_managed_ancestor(tmp_path):
    from molt import checkout_state as cs

    ext, projects, env = _checkout_family(tmp_path)
    owner = projects / "lane"
    owner.mkdir()
    root = cs.scratch_state_root(ext / "tmp", owner=owner)
    other = projects / "other"
    other.mkdir()
    sibling = cs.scratch_state_root(ext / "tmp", owner=other)
    selected = {**env, "TMPDIR": str(root / "deep" / "temp"), "TMP": str(root)}
    resources = cs.checkout_state_environment_roots(
        owner, selected, include_current_process=False
    )
    assert resources == ((root, None),)
    assert not (root / "deep").exists(), "resource selection creates no scratch"
    assert not cs.checkout_state_environment_roots(
        owner, {"TMPDIR": str(ext / "tmp/manual")}, include_current_process=False
    ), "untracked host temp directories must not acquire artifact-root locks"
    now = 2_000_000_000.0
    _age_scratch_tree(root, now - 20 * DAY)
    _age_scratch_tree(sibling, now - 20 * DAY)
    with cs.checkout_state_use(resources, publish=False):
        result = _gc(ext, env, now)
        assert root.is_dir() and str(root) not in _reclaimed(result)
        assert str(sibling) in _reclaimed(result), (
            "a sibling is not this command's resource"
        )
    assert str(root) in _reclaimed(_gc(ext, env, now))


@pytest.mark.parametrize("held", ["nested-lock", "recent-file", "guard", "keyed-guard"])
def test_expired_scratch_retirement_stays_while_custody_or_activity_holds_it(
    tmp_path, held
):
    from contextlib import ExitStack
    from molt.file_locks import _try_acquire_file_lock, _release_file_lock

    ext, _, env = _checkout_family(tmp_path)
    root = ext / "tmp/legacy"
    file = root / "nested/deep/value"
    file.parent.mkdir(parents=True)
    file.write_bytes(b"keep until quiescent")
    now = 2_000_000_000.0
    _age_scratch_tree(root, now - 20 * DAY)
    retired = _historical_retirement(
        root,
        ext,
        reason="scratch",
        owner=str(ext),
        now=now - 8 * DAY,
        kind="scratch",
    )
    with ExitStack() as stack:
        if held == "nested-lock":
            handle = _try_acquire_file_lock(retired.path / "nested/deep/.cargo-lock")
            assert handle is not None
            stack.callback(_release_file_lock, handle)
            _age_scratch_tree(retired.path, now - 20 * DAY)
        elif held == "recent-file":
            os.utime(retired.path / "nested/deep/value", (now, now))
        else:
            markers = retired.path / "memory_guard/active"
            if held == "keyed-guard":
                markers.parent.mkdir(parents=True)
                markers.touch()
                markers = markers.with_name("active-v2") / "91"
            markers.mkdir(parents=True)
            marker = _guard_marker(markers, 91, "child_running")
            _age_scratch_tree(retired.path, now - 20 * DAY)
        assert str(retired.path) not in _reclaimed(_gc(ext, env, now))
        assert (
            retired.path / "nested/deep/value"
        ).read_bytes() == b"keep until quiescent"
        if held in {"guard", "keyed-guard"}:
            marker.unlink()
    _age_scratch_tree(retired.path, now - 20 * DAY)
    assert str(retired.path) in _reclaimed(_gc(ext, env, now))


@pytest.mark.parametrize(
    "rule",
    [
        "owner-once",
        "stamp-resolution",
        "used",
        "idle",
        "orphan",
        "untracked-limit",
        "recursive-activity",
        "control-container",
        "lock",
        "guard",
        "protected-path",
    ],
)
def test_scratch_rules_have_independent_mutation_oracles(tmp_path, monkeypatch, rule):
    """Each plausible omitted rule must fail the unchanged filesystem oracle."""
    from dataclasses import replace
    from tests.process_guard_common import current_thread_only
    from molt import checkout_state as cs

    def patch(module, name, mutant):
        original = getattr(module, name)
        monkeypatch.setattr(
            module,
            name,
            current_thread_only(mutant, original) if callable(mutant) else mutant,
        )

    if rule == "owner-once":
        write = cs._record_checkout_owner

        def rewrite(root, *, owner, kind):
            (root / cs.OWNER_RECORD).unlink(missing_ok=True)
            write(root, owner=owner, kind=kind)

        patch(cs, "_record_checkout_owner", rewrite)
    elif rule == "stamp-resolution":
        patch(cs, "USE_RESOLUTION_S", 0.0)
    elif rule in {"used", "idle"}:
        decide = cs.checkout_state_decision

        def wrong_decision(root, artifact, **kwargs):
            if cs.checkout_state_kind_of(root, artifact) == "scratch":
                return "max-age" if rule == "used" else None
            return decide(root, artifact, **kwargs)

        patch(cs, "checkout_state_decision", wrong_decision)
        patch(dg, "checkout_state_decision", wrong_decision)
    elif rule == "orphan":
        patch(cs, "orphaned_checkout_state", lambda *_: None)
    elif rule == "untracked-limit":
        limits = dg.retention_limits
        patch(
            dg,
            "retention_limits",
            lambda env: replace(limits(env), scratch_idle_s=2 * HOUR),
        )
    elif rule == "recursive-activity":
        inventory = dg._scratch_inventory

        def shallow_activity(path, deadline):
            return replace(
                inventory(path, deadline), mtime=cs.checkout_state_last_use(path)
            )

        patch(dg, "_scratch_inventory", shallow_activity)
    elif rule == "control-container":
        patch(cs, "scratch_control_names", lambda: frozenset())
    elif rule == "lock":
        patch(dg, "region_locked", lambda *_: False)
    elif rule == "guard":
        patch(dg, "_guard_protection", lambda *_: dg._GuardProtection())
    elif rule == "protected-path":
        patch(dg, "_protected_paths", lambda *_, checkout=None: [])

    # The same positive tests run normally above, so fixture failures cannot
    # masquerade as a killed mutant. They inspect actual records and payloads.
    with pytest.raises(AssertionError):
        if rule in {"owner-once", "stamp-resolution"}:
            test_scratch_constructor_binds_one_lane_and_throttles_metadata(
                tmp_path, monkeypatch
            )
        elif rule in {"used", "idle", "orphan"}:
            test_scratch_used_survives_then_idle_or_orphaned_is_deleted(
                tmp_path, rule == "orphan"
            )
        elif rule in {"untracked-limit", "recursive-activity"}:
            test_untracked_scratch_uses_its_registered_limit_and_recursive_last_use(
                tmp_path
            )
        elif rule == "control-container":
            test_scratch_rule_preserves_every_existing_control_container(tmp_path)
        else:
            protection = {
                "lock": "cargo-lock",
                "guard": "guard",
                "protected-path": "path",
            }[rule]
            test_scratch_live_custody_keeps_an_old_root(tmp_path, protection)


@pytest.fixture
def sdk_environment(tmp_path: Path) -> dict[str, str]:
    # The SDK must live outside the artifact root even in an unbound farm clone.
    root = tmp_path / "artifacts"
    root.mkdir()
    return {dx.ARTIFACT_ROOT_ENV: str(root)}


@pytest.mark.parametrize("selector", ["MOLT_LLVM_PREFIX", "LLVM_SYS"])
def test_external_llvm_use_writes_only_admitted_control_files(
    tmp_path: Path, selector: str, sdk_environment: dict[str, str]
) -> None:
    from molt.checkout_state import checkout_state_control_claims, toolchain_state_use
    from molt.dx import storage_write_check
    from molt.llvm_toolchain import required_llvm_backend_pin

    owner = tmp_path / "sdk-owner"
    prefix = owner / "toolchains/llvm-sdk"
    prefix.mkdir(parents=True)
    pin = required_llvm_backend_pin(ROOT)
    assert pin is not None
    name = {
        "MOLT_LLVM_PREFIX": "MOLT_LLVM_PREFIX",
        "LLVM_SYS": pin.env_var,
    }[selector]
    environment = {**sdk_environment, name: str(prefix)}
    with (
        storage_write_check(tmp_path, environment),
        toolchain_state_use((prefix,), create=True),
    ):
        pass
    written = {path for path in (owner / "target").rglob("*") if path.is_file()}
    assert written
    assert all(
        not claim.path.is_relative_to(prefix)
        for claim in checkout_state_control_claims(tmp_path, environment)
    )


def test_an_explicit_wasi_sdk_use_writes_only_admitted_control_files(
    tmp_path: Path,
    sdk_environment: dict[str, str],
) -> None:
    """CI selects its WASI SDK by WASI_SDK_PATH under the runner's temp
    directory, outside the artifact root. Reading it stamps its use; every
    file that use writes must be a control file the environment declares,
    which the storage-write authority admits (run 44486207951 refused
    .../molt-toolchains/target/.disk_guard/checkout-state-locks)."""
    from molt.checkout_state import toolchain_state_use
    from molt.dx import storage_write_check

    toolchains = tmp_path / "runner-temp/molt-toolchains"
    prefix = toolchains / "toolchains/wasi-sdk-34.0-x86_64-linux-d34e38d01e428fe3"
    (prefix / "sdk").mkdir(parents=True)
    environment = {**sdk_environment, "WASI_SDK_PATH": str(prefix / "sdk")}
    with (
        storage_write_check(tmp_path, environment),
        toolchain_state_use((prefix,), create=True),
    ):
        pass
    written = {path for path in (toolchains / "target").rglob("*") if path.is_file()}
    assert written


@pytest.mark.parametrize("over_budget", [False, True])
def test_hot_budget_counts_targets_and_frees_the_excess(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, over_budget: bool
) -> None:
    """HF-942: the hot root's budget covers its checkout targets, not only the
    compile cache; over budget the daily pass frees idle targets even while the
    hot volume has plenty of raw free space."""
    from molt import default_paths

    monkeypatch.setattr(default_paths, "_HOT_STATES", {})
    artifact = tmp_path / "artifact"
    artifact.mkdir()
    hot = tmp_path / "home" / "hot"
    hot.mkdir(parents=True)
    idle = hot / "target" / "lane-idle"
    _make_cargo_target(idle, size_bytes=1 << 20, age_s=3 * HOUR, now=time.time())
    used = dg.hot_root_allocated_bytes(hot)
    assert used > 0
    (artifact / default_paths.HOT_STATE_RECORD).write_text(
        json.dumps(
            {
                "schema": default_paths.HOT_STATE_SCHEMA,
                "root": str(hot),
                "budget_bytes": used // 2 if over_budget else used * 4,
            }
        ),
        encoding="utf-8",
    )
    monkeypatch.setattr(
        dg,
        "_device_of",
        lambda path: (
            None if not path.exists() else 2 if path.is_relative_to(hot) else 1
        ),
    )
    monkeypatch.setattr(dg, "_default_free_fn", lambda _path: lambda: 500 * _GB)
    hot_pressure, *_ = dg.collect(root=artifact, env={})

    assert hot_pressure.root == str(hot)
    assert hot_pressure.triggered is over_budget
    assert (_reclaimed(hot_pressure) == {str(idle)}) is over_budget
    assert idle.is_dir() is not over_budget

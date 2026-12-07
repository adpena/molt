"""The artifact index and its one collector (HF-1047, storage_authority.md).

Every fixture volume lives under ``tmp_path``: no test reads or deletes a
real root.
"""

from __future__ import annotations

import os
import shutil
import subprocess
import sys
import textwrap
import time
from pathlib import Path, PurePosixPath

import pytest

from molt import artifact_index as ai
from molt.checkout_state import record_checkout_owner

MIB = 1 << 20
DAY = 86400.0
SRC = str(Path(__file__).resolve().parents[2] / "src")


def _target(
    root: Path, *parts: str, size: int = MIB, marker: str = "CACHEDIR.TAG"
) -> Path:
    target = root.joinpath("target", *parts)
    (target / "debug").mkdir(parents=True)
    (target / marker).write_text(
        "Signature: 8a477f597d28d172789f06886806bc55\n", encoding="utf-8"
    )
    (target / "debug" / "blob").write_bytes(b"\0" * size)
    return target


def _age(path: Path, at: float) -> None:
    for dirpath, dirnames, filenames in os.walk(path):
        for name in (*dirnames, *filenames):
            os.utime(Path(dirpath, name), (at, at), follow_symlinks=False)
    os.utime(path, (at, at))


def _record(
    target: Path, root: Path, *, lease: Path | None, used_at: float
) -> ai.ArtifactRecord:
    record = ai.record_artifact(target, root=root, lease=lease, used_at=used_at)
    assert record is not None
    if target.is_dir():
        _age(target, used_at)  # The target's own activity matches its record.
    return record


def _reasons(report: ai.CollectionReport) -> dict[str, str]:
    return {
        d.record.path.name: (d.retire or d.keep or ai.KeepReason.NOT_NEEDED).value
        for d in report.decisions
    }


def _exclusive_free(record: ai.ArtifactRecord) -> bool:
    from molt.file_locks import _release_file_lock, _try_acquire_file_lock

    handle = _try_acquire_file_lock(record.index.lock_path(record.key))
    if handle is None:
        return False
    _release_file_lock(handle)
    return True


def _collect(root: Path, **kwargs: object) -> ai.CollectionReport:
    return ai.collect_cargo_targets((root,), mode=ai.CollectMode.APPLY, **kwargs)


def test_a_record_keeps_its_first_lease_and_rejects_forged_paths(
    tmp_path: Path,
) -> None:
    from molt.exact_json import write_exact

    root = tmp_path / "root"
    target = _target(root, "checkouts", "real")
    first = _record(target, root, lease=tmp_path / "gone", used_at=1000.0)
    assert _record(target, root, lease=tmp_path / "b", used_at=2000.0) == first
    assert ai.recorded_lease(target, root) == tmp_path / "gone"
    assert first.relative.as_posix() == "target/checkouts/real"
    assert (
        ai.record_artifact(tmp_path / "x", root=root, lease=None, used_at=1.0) is None
    )
    index = ai.index_for(root)
    assert index is not None
    forged = []
    for relative in ("../escape", "target", "target/checkouts/real/sessions/s"):
        path = index.record_path(
            ai.artifact_key("cargo-target", PurePosixPath(relative))
        )
        document = {"schema": ai.INDEX_SCHEMA, "kind": "cargo-target"}
        write_exact(path, {**document, "path": relative, "lease": None}, exclusive=True)
        forged.append(path)
    # A forged record is reported, never retired; the real one still is.
    report = _collect(root)
    assert _reasons(report) == {"real": "owner-gone"}
    assert sorted(report.invalid_records) == sorted(forged)
    assert (root / "target").is_dir() and all(p.is_file() for p in forged)


def test_adoption_finds_cargo_markers_never_names_and_dry_run_writes_nothing(
    tmp_path: Path,
) -> None:
    from molt.dx import checkout_component

    root = tmp_path / "root"
    checkout = tmp_path / "checkout"
    checkout.mkdir()
    hand = _target(root, "hand-named", marker=".rustc_info.json")
    managed = _target(root, "checkouts", checkout_component(checkout))
    record_checkout_owner(managed, owner=checkout, kind="cargo-target")
    (root / "target" / "lane-not-a-target" / "debug").mkdir(parents=True)
    seen = time.time() - 3 * DAY
    _age(hand, seen)

    before = sorted(root.rglob("*"))
    dry = ai.collect_cargo_targets((root,), mode=ai.CollectMode.DRY_RUN)
    assert sorted(root.rglob("*")) == before
    assert {d.record.path for d in dry.decisions} == {hand, managed}
    assert all(d.adopted for d in dry.decisions)

    applied = _collect(root)
    assert [d.row() for d in applied.decisions] == [d.row() for d in dry.decisions]
    records = {r.path: r for r in ai.read_records(ai.index_for(root))}
    assert records[hand].lease is None and records[managed].lease == checkout
    assert abs(ai._last_use(records[hand]) - seen) < 2


def test_every_spelling_of_a_use_holds_the_one_record(tmp_path: Path) -> None:
    root = tmp_path / "root"
    target = _target(root, "checkouts", "spelled")
    record = _record(target, root, lease=None, used_at=time.time() - 9 * DAY)
    alias = tmp_path / "alias"
    alias.symlink_to(root, target_is_directory=True)
    spellings = [target / "sessions" / "s1", alias / "target" / "checkouts" / "spelled"]
    if (root / "target" / "checkouts" / "SPELLED").exists():  # Case-insensitive.
        spellings.append(root / "target" / "checkouts" / "SPELLED")
    for spelling in spellings:
        with ai.artifact_use((spelling,)):
            assert not _exclusive_free(record), spelling
            with ai.exclusive_artifact_use(target) as exclusive:
                assert exclusive is False
            ai.touch_artifact(target, root=root, at=time.time() - 9 * DAY)
            report = _collect(
                alias, required_free_bytes=1 << 62, measure_free=lambda _p: 0
            )
            assert _reasons(report) == {"spelled": "record-held"}, spelling
        assert time.time() - ai._last_use(record) < 600  # The use touched it.
    with ai.exclusive_artifact_use(target) as exclusive:
        assert exclusive is True and not _exclusive_free(record)
    assert [r.path for r in ai.read_records(ai.index_for(alias))] == [
        ai._canonical_path(target)
    ]


_HOLDER = textwrap.dedent(
    """
    import sys
    from pathlib import Path
    from molt.artifact_index import hold_artifact_use
    hold_artifact_use(Path(sys.argv[1]), lease=Path(sys.argv[2]))
    print("held", flush=True)
    sys.stdin.read()
    """
)


def test_a_launch_records_its_lease_and_holds_the_target_until_exit(
    tmp_path: Path,
) -> None:
    from tests.process_guard_common import start_owned_test_process

    root = tmp_path / "root"
    target = _target(root, "checkouts", "held")
    lease = tmp_path / "gone-checkout"  # Even an orphan stays while held.
    with start_owned_test_process(
        [sys.executable, "-c", _HOLDER, str(target), str(lease)],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        text=True,
    ) as child:
        try:
            assert child.stdout is not None and child.stdout.readline() == "held\n"
            (record,) = ai.read_records(ai.index_for(root))
            assert record.lease == lease
            ai.touch_artifact(target, root=root, at=time.time() - 9 * DAY)
            _age(target, time.time() - 9 * DAY)
            for mode in (ai.CollectMode.DRY_RUN, ai.CollectMode.APPLY):
                report = ai.collect_cargo_targets(
                    (root,),
                    mode=mode,
                    required_free_bytes=1 << 62,
                    measure_free=lambda _p: 0,
                )
                assert _reasons(report) == {"held": "record-held"}
            assert target.is_dir()
        finally:
            child.communicate("")
    assert _exclusive_free(record)
    assert time.time() - ai._last_use(record) < 600  # Touched at exit.


def test_a_checkout_stamp_records_only_its_own_target(tmp_path: Path) -> None:
    from molt.checkout_state import record_checkout_target_use
    from molt.dx import checkout_component

    root = tmp_path / "root"
    checkout = tmp_path / "checkout"
    checkout.mkdir()
    own = _target(root, "checkouts", checkout_component(checkout))
    other = _target(root, "hand-named")
    record_checkout_target_use(own / "sessions" / "s1", checkout=checkout)
    record_checkout_target_use(other, checkout=checkout)
    leases = {r.path: r.lease for r in ai.read_records(ai.index_for(root))}
    assert leases == {own: checkout.resolve()}


class _Volume:
    """Free space that grows by each retired target's bytes."""

    def __init__(self, targets: dict[Path, int]) -> None:
        self.targets = targets

    def __call__(self, _path: Path) -> int:
        return sum(size for path, size in self.targets.items() if not path.exists())


def test_one_volume_retires_orphans_then_least_recent_and_never_a_live_lease(
    tmp_path: Path,
) -> None:
    from molt.file_locks import _release_file_lock, _try_acquire_file_lock

    root = tmp_path / "root"
    now = time.time()
    live = tmp_path / "live-checkout"
    live.mkdir()
    targets = {
        # name: (lease, last use, size)
        "gone": (tmp_path / "gone-checkout", now - 3 * 3600, MIB),
        "leased": (live, now - 9 * DAY, 4 * MIB),
        "building": (tmp_path / "gone-checkout", now - DAY, MIB),
        "stale": (None, now - 300 * DAY, MIB),
        "oldest": (None, now - 5 * DAY, 4 * MIB),
        "older": (None, now - 4 * DAY, 4 * MIB),
        "recent": (None, now - 60, MIB),
        "raw": (None, now - 9 * DAY, MIB),
        "ghost": (None, now, MIB),
    }
    paths = {}
    for name, (lease, used, size) in targets.items():
        paths[name] = _target(root, "checkouts", name, size=size)
        _record(paths[name], root, lease=lease, used_at=used)
    shutil.rmtree(paths["ghost"])
    # A raw cargo writes into the target and never touches the record.
    (paths["raw"] / "debug" / "blob").write_bytes(b"\1" * MIB)
    os.utime(paths["raw"] / "debug")
    lock = _try_acquire_file_lock(paths["building"] / "debug" / ".cargo-lock")
    assert lock is not None
    _age(paths["building"], now - DAY)

    try:
        orphans = _reasons(_collect(root))  # No shortfall: nothing retires by age.
    finally:
        _release_file_lock(lock)
    assert orphans["gone"] == "owner-gone" and orphans["ghost"] == "ghost"
    assert orphans["leased"] == "live-lease" and orphans["building"] == "lock-held"
    assert orphans["stale"] == orphans["oldest"] == "not-needed"

    volume = _Volume(
        {paths[n]: ai.allocated_bytes(paths[n]) for n in ("stale", "oldest", "older")}
    )
    lru = _collect(
        root,
        required_free_bytes=volume.targets[paths["oldest"]] + 1,
        measure_free=volume,
    )
    assert {k: v for k, v in _reasons(lru).items() if v != "not-needed"} == {
        "building": "owner-gone",
        "stale": "lru-shortfall",
        "oldest": "lru-shortfall",
        "leased": "live-lease",
        "recent": "recent-use",
        "raw": "recent-use",
    }
    assert lru.blocking is None and paths["older"].is_dir()

    # A shortfall only a live lease could relieve stops short and names it.
    short = _collect(root, required_free_bytes=1 << 62, measure_free=volume)
    assert _reasons(short)["older"] == "lru-shortfall"
    assert short.blocking is not None
    assert short.blocking.record.path == paths["leased"]
    assert all(paths[n].is_dir() for n in ("leased", "recent", "raw"))


def test_a_retirement_that_frees_nothing_stops_the_lru_pass(tmp_path: Path) -> None:
    root = tmp_path / "root"
    now = time.time()
    first = _target(root, "checkouts", "first", size=4 * MIB)
    second = _target(root, "checkouts", "second", size=4 * MIB)
    _record(first, root, lease=None, used_at=now - 5 * DAY)
    _record(second, root, lease=None, used_at=now - 4 * DAY)
    # A snapshot keeps the blocks: free space never moves.
    report = _collect(
        root, required_free_bytes=1 << 40, measure_free=lambda _p: 1 << 30
    )
    assert _reasons(report) == {"first": "lru-shortfall", "second": "not-needed"}
    assert not first.exists() and second.is_dir()
    assert report.stall is not None and report.stall["path"] == str(first)
    assert report.stall["measured_gain"] == 0 and report.outcome()["stall"] == dict(
        report.stall
    )


def test_a_record_on_another_device_is_kept(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    root = tmp_path / "root"
    target = _target(root, "checkouts", "mounted")
    _record(target, root, lease=tmp_path / "gone", used_at=time.time() - DAY)
    real_lstat = Path.lstat

    class _Other:
        def __init__(self, real: os.stat_result) -> None:
            self.st_dev = real.st_dev + 1

    def lstat(self: Path) -> object:
        info = real_lstat(self)
        return _Other(info) if self == target else info

    monkeypatch.setattr(Path, "lstat", lstat)
    report = _collect(root)
    monkeypatch.undo()
    assert _reasons(report) == {"mounted": "other-device"} and target.is_dir()


def test_build_admission_reclaims_then_admits_or_names_each_lease(
    tmp_path: Path,
) -> None:
    from molt.disk_capacity import DiskCapacityError, admit_build_capacity

    root = tmp_path / "root"
    env = {"MOLT_EXT_ROOT": str(root)}
    lease = tmp_path / "checkout"
    lease.mkdir()
    orphan = _target(root, "checkouts", "orphan")
    leased = _target(root, "checkouts", "leased", size=4 * MIB)
    _record(orphan, root, lease=tmp_path / "gone", used_at=time.time() - DAY)
    _record(leased, root, lease=lease, used_at=time.time() - 9 * DAY)
    output = root / "target" / "checkouts" / "mine"
    output.mkdir()

    def admit(measure: object) -> object:
        return admit_build_capacity(
            (output,), env=env, artifact_root=root, measure_free_bytes=measure
        )

    assert not isinstance(
        admit(lambda _p: 0 if orphan.exists() else 1 << 50), DiskCapacityError
    )
    assert not orphan.exists()
    refused = admit(lambda _p: 0)
    assert isinstance(refused, DiskCapacityError) and leased.is_dir()
    reclaim = refused.diagnostic["artifact_reclaim"]
    assert isinstance(reclaim, dict) and reclaim["root"] == str(root.resolve())
    (kept,) = reclaim["kept"]
    assert kept["reason"] == "live-lease" and kept["lease"] == str(lease)
    assert kept["bytes"] >= 4 * MIB and kept["path"] == str(leased)


def test_a_new_target_falls_back_to_the_next_root_and_stays_there(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Preferred root full of leased targets; the second root admits."""
    from molt import default_paths
    from molt.disk_capacity import place_cargo_target

    artifact, hot = tmp_path / "artifact", tmp_path / "hot"
    artifact.mkdir()
    lease = tmp_path / "other-checkout"
    lease.mkdir()
    leased = _target(hot, "checkouts", "leased", size=4 * MIB)
    _record(leased, hot, lease=lease, used_at=time.time() - 9 * DAY)
    record = default_paths.HotState(hot, budget_bytes=1 << 40, reserve_bytes=0)
    monkeypatch.setattr(default_paths, "hot_state", lambda _root: record)
    preferred = hot / "target" / "checkouts" / "mine"
    fallback = artifact / "target" / "checkouts" / "mine"
    env = {"MOLT_EXT_ROOT": str(artifact)}

    def place(measure: object) -> Path:
        return place_cargo_target(
            (preferred, fallback),
            env=env,
            artifact_root=artifact,
            measure_free_bytes=measure,
        )

    assert place(lambda p: 0 if p.is_relative_to(hot) else 1 << 50) == fallback
    assert leased.is_dir()
    fallback.mkdir(parents=True)
    _record(fallback, artifact, lease=tmp_path / "checkout", used_at=time.time())
    # Free space returns to the preferred root: the existing target stays.
    assert place(lambda _p: 1 << 50) == fallback


_CHILD = textwrap.dedent(
    """
    import sys
    from pathlib import Path
    from molt.artifact_index import CollectionRefused, CollectMode, collect_cargo_targets
    from molt.checkout_state import scratch_state_root
    from molt.temporary_artifacts import StorageCustodyRefused
    root, owner = Path(sys.argv[1]), Path(sys.argv[2])
    for write, refusal in (
        (lambda: collect_cargo_targets((root,), mode=CollectMode.APPLY), CollectionRefused),
        (lambda: scratch_state_root(root / "tmp", owner=owner), StorageCustodyRefused),
    ):
        try:
            write()
            print("written")
        except refusal as refused:
            print(refused)
    """
)


def test_a_test_child_cannot_collect_or_create_outside_its_temporary_storage(
    tmp_path: Path,
) -> None:
    from tests.process_guard_common import start_owned_test_process

    owner = tmp_path / "checkout"
    owner.mkdir()
    inside = tmp_path / "root"
    inside.mkdir()
    # Never created: the refusal comes before any read or write.
    outside = Path("/molt-hf1047-not-an-artifact-root") / tmp_path.name
    # A child that drops every pytest variable is still in the tree (the
    # kernel keeps its parents' environments), and an exported pytest root
    # names no allowed root.
    scrubbed = {"PATH": os.environ.get("PATH", ""), "PYTHONPATH": SRC}
    widened = {**os.environ, "PYTEST_DEBUG_TEMPROOT": "/"}
    results = {}
    for name, root, env in (
        ("inside", inside, scrubbed),
        ("outside", outside, None),
        ("scrubbed", outside, scrubbed),
        ("widened", outside, widened),
    ):
        with start_owned_test_process(
            [sys.executable, "-c", _CHILD, str(root), str(owner)],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            env=env,
        ) as child:
            out, err = child.communicate()
        results[name] = (child.returncode, out, err)
    assert results["inside"][:2] == (0, "written\nwritten\n"), results["inside"]
    for name in ("outside", "scrubbed", "widened"):
        code, out, _ = results[name]
        apply, create = out.splitlines()
        assert code == 0 and "APPLY refused" in apply and str(outside) in apply, out
        assert "scratch root creation refused" in create, out
    assert not outside.exists()


def test_a_creating_selector_for_a_temporary_checkout_writes_only_under_basetemp(
    tmp_path: Path, tmp_path_factory: pytest.TempPathFactory
) -> None:
    from molt import dx, temporary_artifacts
    from molt.checkout_state import _owner_key
    from molt.path_custody import host_path_is_within

    base = tmp_path_factory.getbasetemp()
    checkout = tmp_path / "checkout"
    checkout.mkdir()
    # The host root the guard bound before the session root replaced it.
    host = dx.artifact_root(
        Path(__file__).resolve().parents[2],
        {k: v for k, v in os.environ.items() if k != dx.ARTIFACT_ROOT_ENV},
    )
    # Only names this checkout derives can appear; other sessions on the
    # host write the rest of the listing concurrently.
    ours = {_owner_key("scratch", checkout.resolve())}

    def listing() -> set[str]:
        try:
            return ours & set(os.listdir(host / "tmp"))
        except FileNotFoundError:
            return set()

    before = listing()
    created = (
        dx.scratch_dir(checkout, "probe"),
        dx.scratch_root(checkout, create=True),
        *temporary_artifacts.scratch_roots(checkout, os.environ),
    )
    assert all(host_path_is_within(path, base) for path in created), created
    assert listing() == before == set()


def test_a_stubbed_deletion_reaches_only_this_sessions_guard_scratch(
    tmp_path: Path,
    tmp_path_factory: pytest.TempPathFactory,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    from molt import temporary_artifacts
    from molt.path_custody import host_path_is_within

    monkeypatch.setattr(
        temporary_artifacts,
        "delete_path",
        lambda path, *, owning_root=None: (False, "test double"),
    )
    checkout = tmp_path / "checkout"
    checkout.mkdir()
    base = tmp_path_factory.getbasetemp()
    for root in temporary_artifacts.scratch_roots(checkout, os.environ):
        assert host_path_is_within(root, base), root
    # A real generation: the refusal comes before any read or write.
    real = Path("/molt-hf1047-not-an-artifact-root/gs/v2") / ("0" * 32)
    with pytest.raises(
        temporary_artifacts.StorageCustodyRefused, match="reclamation refused"
    ):
        temporary_artifacts._reclaim_locked(real, {"state": "retained"})
    assert not real.parent.exists()

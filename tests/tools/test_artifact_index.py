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

MIB = 1 << 20
DAY = 86400.0
SRC = str(Path(__file__).resolve().parents[2] / "src")
FULL = {"required_free_bytes": 1 << 62, "measure_free": lambda _p: 0}


def _target(
    root: Path, name: str, size: int = MIB, marker: str = "CACHEDIR.TAG"
) -> Path:
    target = root / "target" / "checkouts" / name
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
    target: Path, root: Path, lease: Path | None, used_at: float
) -> ai.ArtifactRecord:
    path = ai.record_artifact(target, root=root, lease=lease, used_at=used_at)
    index = ai.index_for(root)
    assert path is not None and index is not None
    record = ai._read_record(index, path)
    assert record is not None
    if target.is_dir():
        _age(target, used_at)  # The target's own activity matches its record.
    return record


def _collect(root: Path, **kwargs: object) -> dict[str, str]:
    report = ai.collect_cargo_targets((root,), mode=ai.CollectMode.APPLY, **kwargs)
    return {
        d.record.path.name: (d.retire or d.keep or ai.KeepReason.NOT_NEEDED).value
        for d in report.decisions
    }


def _exclusive_free(record: ai.ArtifactRecord) -> bool:
    from molt.file_locks import _release_file_lock, _try_acquire_file_lock

    handle = _try_acquire_file_lock(record.index.lock_path(record.key))
    if handle is not None:
        _release_file_lock(handle)
    return handle is not None


def test_records_keep_their_first_lease_owner_and_never_retire_a_forgery(
    tmp_path: Path,
) -> None:
    from unittest.mock import patch

    from molt import build_record
    from molt.checkout_state import record_checkout_target_use
    from molt.dx import checkout_component
    from molt.exact_json import write_exact

    root, checkout = tmp_path / "root", tmp_path / "checkout"
    checkout.mkdir()
    target = _target(root, "real")
    first = _record(target, root, tmp_path / "gone", 1000.0)
    assert _record(target, root, tmp_path / "b", 2000.0) == first
    # A checkout's stamp creates a record only for its own target.
    own = _target(root, checkout_component(checkout))
    borrowed = _target(root, "hand-named")
    _age(borrowed, 1000.0)
    # A borrowed directory may allow a current-time stamp only. An old
    # process timestamp must never backdate the actual use.
    with patch.object(time, "time", return_value=1000.0):
        record_checkout_target_use(borrowed, checkout=checkout)
    assert borrowed.stat().st_mtime > 1000.0
    index = ai.index_for(root)
    assert index is not None
    with build_record.recording(tmp_path) as ledger:
        record_checkout_target_use(own / "sessions" / "s1", checkout=checkout)
        record_checkout_target_use(own, checkout=checkout)
    build_record.resolve_observed(ledger, ())
    for rows in (ledger.files, ledger.directories, ledger.probes):
        assert not any(Path(name).is_relative_to(index.directory) for name in rows)
    lock = index.lock_path(next(r.key for r in ai.read_records(index) if r.path == own))
    with build_record.recording(tmp_path) as ledger:
        with ai.artifact_use((own,)):
            assert lock.read_bytes() == b""
    build_record.resolve_observed(ledger, ())
    assert str(lock) in ledger.files
    leases = {r.path.name: r.lease for r in ai.read_records(index)}
    assert leases == {"real": tmp_path / "gone", own.name: checkout.resolve()}
    forged = []
    for relative in ("../escape", "target", "target/checkouts/real/sessions/s"):
        path = index.record_path(
            ai.artifact_key("cargo-target", PurePosixPath(relative))
        )
        document = {"schema": ai.INDEX_SCHEMA, "kind": "cargo-target", "lease": None}
        write_exact(path, {**document, "path": relative}, exclusive=True)
        forged.append(path)
    damaged = _target(root, "damaged")
    damaged_record = _record(damaged, root, None, 1000.0)
    forged.append(index.record_path(damaged_record.key))
    forged[-1].write_bytes(b"{")
    assert damaged not in ai.cargo_targets(root)
    for mode in ai.CollectMode:
        report = ai.collect_cargo_targets((root,), mode=mode)
        assert all(d.record.path != damaged for d in report.decisions)
        assert forged[-1].read_bytes() == b"{"
    assert {d.record.path.name for d in report.decisions if d.retire} == {"real"}
    assert sorted(report.invalid_records) == sorted(forged)
    assert all(p.is_file() for p in forged)
    # Replay discovery just before the damaged winner appeared. The new owner
    # is outside this inventory, even when the target was unrecorded.
    with patch.object(ai, "_unrecorded_targets", return_value=[damaged]):
        raced = ai.collect_cargo_targets((root,), mode=ai.CollectMode.APPLY)
    assert all(d.record.path != damaged for d in raced.decisions)


def test_adoption_finds_cargo_markers_never_names_and_dry_run_writes_nothing(
    tmp_path: Path,
) -> None:
    from molt.checkout_state import record_checkout_owner
    from molt.dx import checkout_component

    root, checkout = tmp_path / "root", tmp_path / "checkout"
    checkout.mkdir()
    hand = _target(root, "hand-named", marker=".rustc_info.json")
    managed = _target(root, checkout_component(checkout))
    record_checkout_owner(managed, owner=checkout, kind="cargo-target")
    (root / "target" / "lane-not-a-target" / "debug").mkdir(parents=True)
    _age(hand, time.time() - 3 * DAY)
    before = sorted(root.rglob("*"))
    dry = ai.collect_cargo_targets((root,), mode=ai.CollectMode.DRY_RUN)
    assert sorted(root.rglob("*")) == before
    assert {d.record.path for d in dry.decisions if d.adopted} == {hand, managed}
    applied = ai.collect_cargo_targets((root,), mode=ai.CollectMode.APPLY)
    assert [d.row() for d in applied.decisions] == [d.row() for d in dry.decisions]
    records = {r.path: r for r in ai.read_records(ai.index_for(root))}
    assert records[hand].lease is None and records[managed].lease == checkout
    assert abs(ai._last_use(records[hand]) - (time.time() - 3 * DAY)) < 60


def test_a_broken_record_directory_is_not_a_concurrent_winner(tmp_path: Path) -> None:
    root = tmp_path / "root"
    target = _target(root, "blocked")
    index = ai.index_for(root)
    assert index is not None
    index.directory.mkdir(parents=True, exist_ok=True)
    (index.directory / "records").touch()
    with pytest.raises(OSError):
        ai.record_artifact(target, root=root, lease=None, used_at=1.0)
    with pytest.raises(OSError):
        ai.hold_artifact_use(target, lease=tmp_path)
    with ai.exclusive_artifact_use(target) as free:
        assert free


def test_failed_stamp_releases_only_new_holds(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    root = tmp_path / "root"
    target = _target(root, "stamping")
    _record(target, root, None, time.time())

    def denied(*args: object, **kwargs: object) -> None:
        raise PermissionError("stamp")

    with monkeypatch.context() as patch:
        patch.setattr(ai, "_touch_use", denied)
        with pytest.raises(PermissionError, match="stamp"):
            ai.hold_artifact_use(target, lease=None)
    with ai.exclusive_artifact_use(target) as free:
        assert free


@pytest.mark.parametrize("before_publication", [True, False])
def test_use_during_adoption_survives_pressure(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, before_publication: bool
) -> None:
    from molt import file_publication

    root = tmp_path / "root"
    target = _target(root, "active")
    _age(target, time.time() - 3 * DAY)
    publish = file_publication._publish_exclusive

    def publish_during_use(
        staged: Path,
        destination: Path,
        *,
        durability: file_publication.PublicationDurability,
    ) -> None:
        if not before_publication:
            publish(staged, destination, durability=durability)
        with ai.artifact_use((target,)):
            pass
        if before_publication:
            publish(staged, destination, durability=durability)

    monkeypatch.setattr(file_publication, "_publish_exclusive", publish_during_use)
    assert _collect(root, **FULL) == {"active": "recent-use"}
    assert target.is_dir()


def test_every_spelling_of_a_use_holds_the_one_record(tmp_path: Path) -> None:
    root = tmp_path / "root"
    target = _target(root, "spelled")
    record = _record(target, root, None, time.time() - 9 * DAY)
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
            assert _collect(alias, **FULL) == {"spelled": "record-held"}, spelling
        assert time.time() - ai._last_use(record) < 600  # The use touched it.
    with ai.exclusive_artifact_use(target) as exclusive:
        assert exclusive is True and not _exclusive_free(record)
    assert [r.path for r in ai.read_records(ai.index_for(alias))] == [
        ai._canonical_path(target)
    ]


_HOLDER = """
import sys
from pathlib import Path
from molt.artifact_index import hold_artifact_use
hold_artifact_use(Path(sys.argv[1]), lease=None)
hold_artifact_use(Path(sys.argv[1]), lease=Path(sys.argv[2]))
print("held", flush=True)
sys.stdin.read()
"""


def test_a_launch_records_its_lease_and_holds_the_target_until_exit(
    tmp_path: Path,
) -> None:
    from tests.process_guard_common import start_owned_test_process

    root = tmp_path / "root"
    target = _target(root, "held")
    lease = tmp_path / "gone-checkout"  # Even an orphan stays while held.
    argv = [sys.executable, "-c", _HOLDER, str(target), str(lease)]
    pipes = {"stdin": subprocess.PIPE, "stdout": subprocess.PIPE, "text": True}
    with start_owned_test_process(argv, **pipes) as child:
        try:
            assert child.stdout is not None and child.stdout.readline() == "held\n"
            (record,) = ai.read_records(ai.index_for(root))
            assert record.lease == lease
            ai.touch_artifact(target, root=root, at=time.time() - 9 * DAY)
            _age(target, time.time() - 9 * DAY)
            assert _collect(root, **FULL) == {"held": "record-held"}
        finally:
            child.communicate("")
    assert _exclusive_free(record)
    assert time.time() - ai._last_use(record) < 600  # Touched at exit.


def test_one_volume_retires_orphans_then_least_recent_and_never_a_live_lease(
    tmp_path: Path,
) -> None:
    from molt.file_locks import _release_file_lock, _try_acquire_file_lock

    root, now, live = tmp_path / "root", time.time(), tmp_path / "live"
    live.mkdir()
    gone = tmp_path / "gone"
    plan = {  # name: (lease, last use, size)
        "gone": (gone, now - 3 * 3600, MIB),
        "leased": (live, now - 9 * DAY, 4 * MIB),
        "building": (gone, now - DAY, MIB),
        "stale": (None, now - 300 * DAY, MIB),
        "oldest": (None, now - 5 * DAY, 4 * MIB),
        "older": (None, now - 4 * DAY, 4 * MIB),
        "recent": (None, now - 60, MIB),
        "raw": (None, now - 9 * DAY, MIB),
        "ghost": (None, now, MIB),
    }
    paths = {name: _target(root, name, size) for name, (_, _, size) in plan.items()}
    for name, (lease, used, _) in plan.items():
        _record(paths[name], root, lease, used)
    shutil.rmtree(paths["ghost"])
    # A raw cargo writes into the target and never touches the record.
    (paths["raw"] / "debug" / "blob").write_bytes(b"\1" * MIB)
    os.utime(paths["raw"] / "debug")
    lock = _try_acquire_file_lock(paths["building"] / "debug" / ".cargo-lock")
    assert lock is not None
    _age(paths["building"], now - DAY)
    try:
        orphans = _collect(root)  # No shortfall: nothing retires by age.
    finally:
        _release_file_lock(lock)
    kept = ("gone", "ghost", "leased", "building", "stale")
    assert [orphans[k] for k in kept] == [
        *("owner-gone", "ghost", "live-lease", "lock-held", "not-needed")
    ]
    sizes = {
        paths[n]: ai.allocated_bytes(paths[n]) for n in ("stale", "oldest", "older")
    }

    def volume(_path: Path) -> int:  # Free space grows by each retired target.
        return sum(size for path, size in sizes.items() if not path.exists())

    need = sizes[paths["oldest"]] + 1
    lru = _collect(root, required_free_bytes=need, measure_free=volume)
    assert {k: v for k, v in lru.items() if v != "not-needed"} == {
        "building": "owner-gone",
        "stale": "lru-shortfall",
        "oldest": "lru-shortfall",
        "leased": "live-lease",
        "recent": "recent-use",
        "raw": "recent-use",
    }
    # A shortfall only a live lease could relieve stops short and names it.
    short = ai.collect_cargo_targets(
        (root,),
        mode=ai.CollectMode.APPLY,
        required_free_bytes=1 << 62,
        measure_free=volume,
    )
    assert short.blocking is not None and short.blocking.record.path == paths["leased"]
    assert all(paths[n].is_dir() for n in ("leased", "recent", "raw"))
    assert not paths["older"].exists()
    # A retirement that frees nothing (a snapshot keeps the blocks) stops the pass.
    for name in ("first", "second"):
        _record(_target(root, name, 4 * MIB), root, None, now - 30 * DAY)
    stalled = ai.collect_cargo_targets((root,), mode=ai.CollectMode.APPLY, **FULL)
    assert stalled.stall is not None and stalled.stall["measured_gain"] == 0
    alive = [(root / "target/checkouts" / n).is_dir() for n in ("first", "second")]
    assert sorted(alive) == [False, True]  # One retirement, then the pass stops.


@pytest.mark.skipif(os.name == "nt", reason="POSIX symlink oracle")
def test_a_linked_ancestor_never_moves_another_tree_into_the_tombstones(
    tmp_path: Path,
) -> None:
    root, elsewhere = tmp_path / "root", tmp_path / "elsewhere"
    target = _target(root, "linked")
    _record(target, root, None, time.time() - 30 * DAY)
    # The container becomes a link to another tree on the same device.
    (root / "target" / "checkouts").rename(elsewhere)
    (root / "target" / "checkouts").symlink_to(elsewhere)
    assert _collect(root, **FULL) == {"linked": "delete-failed"}
    assert (elsewhere / "linked" / "debug" / "blob").stat().st_size == MIB
    index = ai.index_for(root)
    assert index is not None and not any(index.tombstones.glob("*"))


def test_admission_reclaims_then_names_each_lease(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from molt import default_paths
    from molt.disk_capacity import DiskCapacityError, admit_build_capacity

    root, hot, lease = tmp_path / "root", tmp_path / "hot", tmp_path / "checkout"
    lease.mkdir()
    env = {"MOLT_EXT_ROOT": str(root)}
    orphan, leased = _target(root, "orphan"), _target(root, "leased", 4 * MIB)
    _record(orphan, root, tmp_path / "gone", time.time() - DAY)
    _record(leased, root, lease, time.time() - 9 * DAY)
    output = root / "target" / "checkouts" / "mine"
    output.mkdir()

    def admit(measure: object) -> object:
        return admit_build_capacity(
            (output,), env=env, artifact_root=root, measure_free_bytes=measure
        )

    admitted = admit(lambda _p: 0 if orphan.exists() else 1 << 50)
    assert not isinstance(admitted, DiskCapacityError) and not orphan.exists()

    def unexpected_target_walk(target: Path) -> int:
        pytest.fail(f"walked {target} on an admission refusal or placement probe")

    monkeypatch.setattr(ai, "allocated_bytes", unexpected_target_walk)
    refused = admit(lambda _p: 0)
    assert isinstance(refused, DiskCapacityError) and leased.is_dir()
    reclaim = refused.diagnostic["artifact_reclaim"]
    assert isinstance(reclaim, dict)
    (kept,) = reclaim["kept"]
    assert [kept[k] for k in ("reason", "lease", "path")] == [
        *("live-lease", str(lease), str(leased))
    ]
    assert kept["bytes"] is None
    # Take the already available volume without estimating reclaimed bytes.
    _record(_target(hot, "leased", 4 * MIB), hot, lease, time.time() - 9 * DAY)
    record = default_paths.HotState(hot, budget_bytes=1 << 40, reserve_bytes=0)
    monkeypatch.setattr(default_paths, "hot_state", lambda _root: record)
    # A caller with an explicit hot target can resume an interrupted retirement.
    hot_target = hot / "target/checkouts/mine2"
    hot_index = ai.index_for(hot)
    assert hot_index is not None
    tombstone = hot_index.tombstones / "pending"
    tombstone.mkdir(parents=True)
    (tombstone / "payload").write_bytes(b"\0" * (8 * MIB))

    def measure(path: Path) -> int:
        return 1 << 50 if path.is_relative_to(hot) and not tombstone.exists() else 0

    resumed = admit_build_capacity(
        (hot_target,), env=env, artifact_root=root, measure_free_bytes=measure
    )
    assert not isinstance(resumed, DiskCapacityError)
    assert not tombstone.exists() and leased.is_dir()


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


def test_a_test_process_cannot_collect_create_or_reclaim_outside_its_storage(
    tmp_path: Path,
) -> None:
    from molt import temporary_artifacts
    from tests.process_guard_common import start_owned_test_process

    owner, inside = tmp_path / "checkout", tmp_path / "root"
    owner.mkdir()
    inside.mkdir()
    # Never created: the refusal comes before any read or write.
    outside = Path("/molt-hf1047-not-an-artifact-root") / tmp_path.name
    # A child that drops every pytest variable is still in the tree (the
    # kernel keeps its parents' environments), and an exported pytest root
    # names no allowed root.
    scrubbed = {"PATH": os.environ.get("PATH", ""), "PYTHONPATH": SRC}
    widened = {**os.environ, "PYTEST_DEBUG_TEMPROOT": "/"}
    for name, root, env in (
        ("inside", inside, scrubbed),
        ("scrubbed", outside, scrubbed),
        ("widened", outside, widened),
    ):
        argv = [sys.executable, "-c", _CHILD, str(root), str(owner)]
        with start_owned_test_process(
            argv, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, env=env
        ) as child:
            out, err = child.communicate()
        assert child.returncode == 0, (name, err)
        if name == "inside":
            assert out == "written\nwritten\n", err
            continue
        apply, create = out.splitlines()
        assert "APPLY refused" in apply and str(outside) in apply, out
        assert "scratch root creation refused" in create, out
    generation = outside / "gs" / "v2" / ("0" * 32)
    with pytest.raises(temporary_artifacts.StorageCustodyRefused, match="reclamation"):
        temporary_artifacts._reclaim_locked(generation, {"state": "retained"})
    assert not outside.exists()

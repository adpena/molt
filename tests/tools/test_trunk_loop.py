from __future__ import annotations

import json
import os
import shutil
import subprocess
import sys
import time
import zipfile
from pathlib import Path
from types import SimpleNamespace
from typing import Literal

import pytest

from tests.process_guard_common import (
    check_output_guarded_test_process,
    close_owned_test_process,
    run_custody_subject_process,
    start_owned_test_process,
)
from tools import cross_run, trunk_loop

CELLS = ("portability.queue.linux",)


def _member(name: str, size: int = 1) -> zipfile.ZipInfo:
    item = zipfile.ZipInfo(name)
    item.file_size = size
    return item


def test_cell_results_may_nest_receipt_detail():
    # The proof executor writes guard profiles under `<receipt>.d/`; postsubmit
    # collection refused them on 2026-11-07 because non-landing runs were held
    # to exactly `cell/file`.
    for name in (
        "portability.queue.linux/receipt.json",
        "portability.queue.linux/receipt.d/"
        "portability.queue.linux.attempt-1.profile.jsonl",
    ):
        path = trunk_loop.admitted_result_member(_member(name), CELLS)
        assert path.parts[0] == "portability.queue.linux"


@pytest.mark.parametrize(
    "name, size",
    [
        ("portability.queue.linux", 1),  # no file below the cell
        ("/portability.queue.linux/receipt.json", 1),
        ("portability.queue.linux/../escape.json", 1),
        ("portability.queue.linux\\..\\escape.json", 1),
        ("other.cell/receipt.json", 1),
        ("portability.queue.linux/" + "/".join(["d"] * 16) + "/deep.json", 1),
        ("portability.queue.linux/receipt.json", 512 * 1024 * 1024 + 1),
    ],
)
def test_result_members_stay_inside_a_selected_cell(name, size):
    with pytest.raises(ValueError, match="unexpected result archive member"):
        trunk_loop.admitted_result_member(_member(name, size), CELLS)


def test_declared_evidence_rides_in_the_cell_stage(tmp_path: Path) -> None:
    """The run checkout is retired; the stage archive carries its evidence."""
    checkout, stage = (
        tmp_path / "checkout",
        tmp_path / "stage" / "performance.instructions",
    )
    evidence = checkout / "proof-receipts/evidence/instructions"
    (evidence / "programs").mkdir(parents=True)
    (evidence / "verdict.json").write_text("{}", encoding="utf-8")
    (evidence / "programs/loop.py").write_text("print(1)\n", encoding="utf-8")
    stage.mkdir(parents=True)
    receipt = {
        "commands": [
            {"evidence_outputs": [{"path": "proof-receipts/evidence/instructions"}]},
            {"evidence_outputs": []},
        ]
    }
    trunk_loop.copy_declared_evidence(receipt, checkout, stage)
    copied = stage / "evidence/proof-receipts/evidence/instructions"
    assert (copied / "verdict.json").read_text(encoding="utf-8") == "{}"
    assert (copied / "programs/loop.py").is_file()
    member = "performance.instructions/evidence/proof-receipts/evidence/instructions/verdict.json"
    assert (
        trunk_loop.admitted_result_member(
            _member(member), ("performance.instructions",)
        ).name
        == "verdict.json"
    )
    with pytest.raises(ValueError):
        trunk_loop.copy_declared_evidence(
            {"commands": [{"evidence_outputs": [{"path": "../escape"}]}]},
            checkout,
            stage,
        )


def test_zstd_run_restores_zip_members(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    if shutil.which("zstd") is None:
        pytest.skip("host has no zstd executable")
    from molt import disk_capacity

    (tmp_path / "landing").mkdir()
    (tmp_path / "landing/receipt.json").write_bytes(b"{}\n")
    path = tmp_path / trunk_loop.ResultArchive.ZSTD
    terminal = tmp_path / "terminal.json"
    record = {
        "cells": ["landing"],
        "commit": "commit",
        "run_id": "run",
        "landing": {"purpose": cross_run.FarmPurpose.POSTSUBMIT},
    }

    def publish() -> None:
        trunk_loop.publish_worker_result(
            record,
            tmp_path,
            [],
            trunk_loop.TerminalStatus.SUCCESS,
            terminal=terminal.name,
            slot_acquired_at=None,
        )

    def no_room(*_args: object, **_kwargs: object) -> None:
        assert not path.exists()
        raise OSError("archive creation would cross the disk floor")

    with monkeypatch.context() as refused:
        refused.setattr(disk_capacity, "require_storage_capacity", no_room)
        with pytest.raises(OSError, match="creation would cross the disk floor"):
            publish()
    assert not path.exists() and not terminal.exists()
    publish()
    assert json.loads(terminal.read_bytes())["archive_bytes"] == path.stat().st_size
    monkeypatch.setattr(
        trunk_loop, "disk_usage", lambda _: shutil._ntuple_diskusage(1000, 775, 225)
    )
    with (
        pytest.raises(OSError, match="free-space floor"),
        trunk_loop._result_zip(path, "r"),
    ):
        pytest.fail("restore opened an archive beyond the disk floor")
    monkeypatch.setattr(
        trunk_loop,
        "disk_usage",
        lambda _: shutil._ntuple_diskusage(1 << 40, 0, 1 << 40),
    )
    with trunk_loop._result_zip(path, "r") as archive:
        assert archive.read("landing/receipt.json") == b"{}\n"


@pytest.mark.parametrize("admitted", [True, False])
def test_archive_transfer_and_restore_share_evidence_lease(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, admitted: bool
) -> None:
    from molt import file_locks

    if shutil.which("zstd") is None:
        pytest.skip("host has no zstd executable")
    root = tmp_path / "commit" / "host"
    record_path = root / "runs/run/run.json"
    record_path.parent.mkdir(parents=True)
    archive_path = tmp_path / trunk_loop.ResultArchive.ZSTD
    with trunk_loop._result_zip(archive_path, "x") as archive:
        archive.writestr(
            "landing/receipt.json",
            json.dumps({"source_commit": "commit", "source_tree_state": "clean"}),
        )
        archive.writestr("landing/output.txt", b"result")

    lock_path = tmp_path / "archive-restore.lock"
    archive_bytes = archive_path.stat().st_size
    downloaded = []

    def assert_restore_owns_lease() -> None:
        competing = file_locks._try_acquire_file_lock(lock_path, create=False)
        if competing is not None:
            file_locks._release_file_lock(competing)
            pytest.fail("another run can restore against the same free space")
        assert lock_path.is_file()

    def measure(_path: Path) -> shutil._ntuple_diskusage:
        assert_restore_owns_lease()
        return shutil._ntuple_diskusage(1 << 40, 0, 1 << 40)

    def download(name: str, destination: Path) -> None:
        assert_restore_owns_lease()
        assert name == archive_path.name
        shutil.copyfile(archive_path, destination)
        downloaded.append(destination)

    def capacity(paths: tuple[Path, ...], *, kind: str, additional_bytes: int) -> None:
        assert_restore_owns_lease()
        assert paths == (record_path.parent,)
        assert kind == "integration-receipts"
        if not downloaded:
            assert additional_bytes == archive_bytes
            if not admitted:
                raise OSError("transfer would cross the disk floor")

    admit = trunk_loop.admitted_result_member

    def checked_member(
        item: zipfile.ZipInfo, cells: tuple[str, ...]
    ) -> trunk_loop.PurePosixPath:
        assert_restore_owns_lease()
        return admit(item, cells)

    monkeypatch.setattr(trunk_loop, "disk_usage", measure)
    monkeypatch.setattr(trunk_loop, "admitted_result_member", checked_member)
    from molt import disk_capacity

    monkeypatch.setattr(disk_capacity, "require_storage_capacity", capacity)
    terminal = {
        "archive": archive_path.name,
        "archive_bytes": archive_bytes,
        "archive_sha256": trunk_loop.digest(archive_path),
        "status": "success",
        "commit": "commit",
        "run_id": "run",
        "cells": [{"id": "landing", "receipt": True}],
    }

    class ArchiveTransport(cross_run.SSHTransport):
        def __init__(self) -> None:
            pass

        def pull(self, remote_name: str, destination: Path) -> None:
            download(remote_name, destination)

    def restore() -> trunk_loop.TerminalStatus:
        return trunk_loop._retain_terminal_archive(
            ArchiveTransport(),
            record_path,
            {"cells": ("landing",), "run_id": "run", "commit": "commit"},
            terminal,
            linux=True,
        )

    if not admitted:
        with pytest.raises(OSError, match="transfer would cross the disk floor"):
            restore()
        assert downloaded == []
        return
    assert restore() == trunk_loop.TerminalStatus.SUCCESS
    assert (root / "landing/run/output.txt").read_bytes() == b"result"
    available = file_locks._try_acquire_file_lock(lock_path, create=False)
    assert available is not None
    file_locks._release_file_lock(available)


class _Probe:
    def __init__(self, answer: str) -> None:
        self.answer, self.scripts = answer, []

    def shell_command(self, script: str, *, timeout: int = 60) -> str:
        self.scripts.append(script)
        return self.answer

    def remote_path(self, name: str) -> str:
        return "/stage/" + name


@pytest.mark.parametrize("discard_suffices", [True, False])
def test_lima_backing_refusal_recovers_only_the_remaining_guest_deficit(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, discard_suffices: bool
) -> None:
    from molt import disk_capacity

    gib = 1024**3
    host = cross_run.Host(
        name="farm",
        target="aarch64-unknown-linux-gnu",
        transport="ssh",
        os=cross_run.HostOS.LINUX,
        lima_vm="farm",
        custody_root="/home/u/Molt",
        checkout="/home/u/Molt/molt-src",
        remote_dir="/home/u/Molt/tmp/trunk-loop",
    )
    free = iter([40, 45] if discard_suffices else [40, 43, 45])
    transport = _Probe("")

    def admit(_paths: tuple[Path, ...], **_options: object) -> None:
        available = next(free)
        if available < 45:
            probe = disk_capacity.DiskCapacityProbe(
                tmp_path, tmp_path, available * gib, 45 * gib
            )
            raise disk_capacity.DiskCapacityError("shortfall", {}, rejected=(probe,))

    monkeypatch.setattr(disk_capacity, "require_storage_capacity", admit)
    deficit = trunk_loop.lima_backing_deficit(host, transport)
    assert deficit == (0 if discard_suffices else 2 * gib)
    assert len(transport.scripts) == 1
    assert "fstrim" in transport.scripts[0]
    assert "disk_guard" not in transport.scripts[0]
    request = dict(
        purpose="exec", gates=[], toolchains=[], keep_going=False, reclaim_bytes=deficit
    )
    assert trunk_loop.reclaim_only(["landing"], request)
    for invalid in (
        dict(gates=[{"command": ["cargo", "build"]}]),
        dict(toolchains=["cargo"]),
        dict(purpose="postsubmit"),
        dict(reclaim_bytes=-1),
    ):
        assert not trunk_loop.reclaim_only(["landing"], {**request, **invalid})
    assert not trunk_loop.reclaim_only(["landing", "other"], request)


@pytest.mark.parametrize(
    "closure", ["cancelled", "vanished", "corrupt-results", "mismatched-terminal"]
)
def test_lima_reservation_excludes_local_cargo_until_run_closure(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, closure: str
) -> None:
    from molt.disk_capacity import BuildVolume, DiskCapacityError

    gib = 1024**3
    volume = BuildVolume.at(tmp_path)
    monkeypatch.setattr(
        BuildVolume, "_lock", property(lambda dev: tmp_path / f"{dev.device}.lock")
    )
    first, second = (f"20261210T000000Z-{ordinal:032x}" for ordinal in (1, 2))
    commit = "1" * 40
    record_path = tmp_path / commit / "lima" / "runs" / first / "run.json"
    nonce = first.partition("-")[2]
    record: dict[str, object] = {
        "schema": trunk_loop.SCHEMA,
        "host": {"name": "lima"},
        "run_id": first,
        "commit": commit,
        "state": trunk_loop.RunState.PREPARING.value,
        "lima_backing_device": volume.device,
        "stage": f"/tmp/molt-cross-{nonce}",
        "nonce": nonce,
        "launch_attempted_at": "2026-12-10T00:00:00+00:00",
    }

    def free(_path: Path) -> int:
        return 45 * gib

    def reserve(owner: str) -> None:
        volume.reserve_lima(commit, owner, tmp_path, 20 * gib, measure_free_bytes=free)

    with volume.local_cargo():
        with pytest.raises(DiskCapacityError, match="live Cargo build"):
            reserve(first)
    trunk_loop._write_run_record(record_path, record)
    reserve(first)
    if closure == "cancelled":
        trunk_loop.transition(record, trunk_loop.RunState.LAUNCHED)
        trunk_loop._write_run_record(record_path, record)
    with volume.local_cargo() as committed:
        # Local Cargo admits above the Lima run's bound instead of refusing.
        assert committed == 20 * gib
    trunk_loop._release_terminal_holds(volume, tmp_path, "lima")
    with pytest.raises(DiskCapacityError) as excess:
        reserve(second)
    assert excess.value.rejected[0].required_bytes == 65 * gib
    if closure == "cancelled":
        trunk_loop.transition(record, trunk_loop.RunState.CANCELLED)
        # The collector exits between publishing closure and releasing space.
        trunk_loop.write_json(record_path, {**record, "nonce": "other"})
        trunk_loop._release_terminal_holds(volume, tmp_path, "lima")
        with pytest.raises(DiskCapacityError):
            reserve(second)
        trunk_loop.write_json(record_path, record)
        trunk_loop._release_terminal_holds(volume, tmp_path, "lima")
    else:

        def inactive(
            transport: object, stage: str, *, wait_s: int, fence_nonce: str
        ) -> tuple[bool, dict | None]:
            assert wait_s == 0
            assert fence_nonce == nonce and stage == record["stage"]
            if closure in {"corrupt-results", "mismatched-terminal"}:
                return False, {
                    "run_id": first if closure == "corrupt-results" else second,
                    "commit": record["commit"],
                    "archive_sha256": "1" * 64,
                    "status": "infrastructure",
                }
            return False, None

        host = SimpleNamespace(os=cross_run.HostOS.LINUX, name="lima")
        transport = SimpleNamespace(pull=lambda _remote, _local: None)
        monkeypatch.setattr(
            trunk_loop, "transfer_for_record", lambda _record: (host, transport)
        )
        monkeypatch.setattr(trunk_loop, "observe_farm_service", inactive)
        if closure == "corrupt-results":
            corrupt = record_path.with_name("results.zip")
            corrupt.write_bytes(b"corrupt results")
            with pytest.raises(
                trunk_loop.ResultRefused, match="result archive differs"
            ):
                trunk_loop._collect_live(record_path, record)
            assert corrupt.read_bytes() == b"corrupt results"
            assert record["state"] == trunk_loop.RunState.PREPARING
        elif closure == "mismatched-terminal":
            with pytest.raises(
                trunk_loop.ResultRefused, match="does not bind this run"
            ):
                trunk_loop._collect_live(record_path, record)
            assert record["state"] == trunk_loop.RunState.PREPARING
        else:
            with pytest.raises(
                trunk_loop.WorkerVanished, match="gone with no terminal receipt"
            ):
                trunk_loop._collect_live(record_path, record)
            assert record["state"] == trunk_loop.RunState.VANISHED
    with volume.local_cargo(), volume.local_cargo():
        pass
    reserve(second)
    volume.release_lima(commit, second)


@pytest.mark.skipif(sys.platform != "linux", reason="Linux farm flock")
def test_host_busy_keeps_a_live_slot_removed_from_inventory(tmp_path: Path) -> None:
    from molt.file_locks import _release_file_lock, _try_acquire_file_lock

    host = cross_run.Host(
        name="farm",
        target="aarch64-unknown-linux-gnu",
        transport="ssh",
        os=cross_run.HostOS.LINUX,
        custody_root="/home/u/Molt",
        remote_dir=str(tmp_path),
        max_workers=1,
    )

    class Transport:
        def shell_command(self, script: str, *, timeout: int = 60) -> str:
            return run_custody_subject_process(
                ["/bin/sh", "-c", script],
                capture_output=True,
                text=True,
                encoding="utf-8",
                timeout=timeout,
                check=True,
            ).stdout.strip()

    transport = Transport()
    lock = _try_acquire_file_lock(tmp_path / "trunk-worker.1.lock")
    assert lock is not None
    try:
        assert trunk_loop.host_busy(host, transport)
    finally:
        _release_file_lock(lock)
    assert not trunk_loop.host_busy(host, transport)


def test_host_busy_dispatches_to_the_native_windows_probe() -> None:
    host = SimpleNamespace(remote_dir=r"C:\Molt's cache", is_windows=True)
    probe = _Probe("busy")
    assert trunk_loop.host_busy(host, probe)
    assert "'C:\\Molt''s cache'" in probe.scripts[0]
    assert "flock" not in probe.scripts[0]

    with pytest.raises(ValueError, match="unexpected worker-slot probe result"):
        trunk_loop.host_busy(host, _Probe("unknown"))


def test_if_idle_stages_nothing_while_the_host_is_busy(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    def staged(*args: object, **kwargs: object) -> None:
        raise AssertionError("a busy host must not be staged or retired")

    monkeypatch.setattr(trunk_loop, "host_busy", lambda host, transport: True)
    monkeypatch.setattr(trunk_loop, "start", staged)
    monkeypatch.setattr(trunk_loop, "retire_terminal_runs", staged)
    argv = ["run", "--host", "molt-gate", "--commit", "HEAD"]
    argv += ["--cell", "performance.instructions", "--if-idle"]
    assert trunk_loop.main(argv) == 0
    assert "busy; nothing staged, not measured" in capsys.readouterr().out


def test_a_busy_farm_host_queues_runs_across_its_worker_slots(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Each run takes a free worker slot; a second run takes the second slot
    while the first is held, and a run that finds every slot busy waits, then
    reports the host busy instead of refusing at once. A free slot goes to the
    oldest waiting run of the highest rank (a landing before post-submit
    before lane work), never to a younger poller."""
    from molt import host_capacity
    from molt.file_locks import FileLockTimeout, _release_file_lock
    from tools import trunk_loop

    host = cross_run.Host(
        name="farm",
        target="aarch64-unknown-linux-gnu",
        transport="ssh",
        os=cross_run.HostOS.LINUX,
        custody_root=str(tmp_path),
        remote_dir=str(tmp_path),
        max_workers=2,
    )
    locks = trunk_loop.worker_slot_locks(host)
    first = trunk_loop._acquire_worker_slot(
        tmp_path,
        locks,
        overlap_floor=0,
        growth_bytes=0,
        purpose=cross_run.FarmPurpose.EXEC,
        arrival_ns=10,
    )
    second = trunk_loop._acquire_worker_slot(
        tmp_path,
        locks,
        overlap_floor=0,
        growth_bytes=0,
        purpose=cross_run.FarmPurpose.EXEC,
        arrival_ns=20,
    )

    # Concurrent slots never share a Cargo target: one worktree's crates
    # would overwrite the other's between a build and its link.
    assert first.index is not None and second.index is not None
    targets = {
        trunk_loop.slot_cargo_target(tmp_path, first.index),
        trunk_loop.slot_cargo_target(tmp_path, second.index),
    }
    assert targets == {
        tmp_path / "target" / ".farm-slot-0" / "target" / "cargo",
        tmp_path / "target" / ".farm-slot-1" / "target" / "cargo",
    }
    assert {Path(slot.lock.registry_key) for slot in (first, second)} == set(locks)
    monkeypatch.setattr(trunk_loop, "WORKER_SLOT_WAIT_S", 0)
    try:
        trunk_loop._acquire_worker_slot(
            tmp_path,
            locks,
            overlap_floor=0,
            growth_bytes=0,
            purpose=cross_run.FarmPurpose.EXEC,
            arrival_ns=30,
        )
    except FileLockTimeout as exc:
        assert "among 2" in str(exc)
    else:
        raise AssertionError("a third run took a slot two runs hold")
    from molt.file_locks import _try_acquire_file_lock
    from tools.trunk_landing import SelectedGate, gate_records

    request = {"gates": gate_records([SelectedGate(("python", "-V"), ("python",))])}
    demand = trunk_loop.FarmDemand.selected(["landing"], request)
    assert not demand.builds
    assert 0 < demand.growth(host) < 25 * 1024**3
    light = trunk_loop._acquire_worker_slot(
        tmp_path,
        locks,
        purpose=cross_run.FarmPurpose.EXEC,
        arrival_ns=40,
        overlap_floor=demand.overlap_floor(host, {}),
        growth_bytes=0,
    )
    assert light.index is None
    assert _try_acquire_file_lock(tmp_path / trunk_loop.RUN_LOCK) is None
    _release_file_lock(light.lock)
    post = trunk_loop._acquire_worker_slot(
        tmp_path,
        locks,
        purpose=cross_run.FarmPurpose.POSTSUBMIT,
        arrival_ns=41,
        overlap_floor=None,
        growth_bytes=0,
    )
    try:
        assert post.index is None
        assert _try_acquire_file_lock(tmp_path / trunk_loop.POSTSUBMIT_RUN_LOCK) is None
    finally:
        _release_file_lock(post.lock)
    request["gates"] += gate_records([SelectedGate(("cargo", "check"), ("cargo",))])
    assert trunk_loop.FarmDemand.selected(["landing"], request).shared
    _release_file_lock(first.lock)
    # WSL admitted placement alongside postsubmit. A free lower slot
    # did not mean their two Cargo builds could both retain the floor.
    # A run short of room reclaims once, then refuses with the numbers;
    # it never waits (2026-12-13: a precheck waited 2,368 s).
    available = trunk_loop.disk_usage(tmp_path).free
    reclaims: list[int] = []
    with pytest.raises(FileLockTimeout, match="farm admission refused"):
        trunk_loop._acquire_worker_slot(
            tmp_path,
            locks,
            purpose=cross_run.FarmPurpose.LANDING,
            arrival_ns=29,
            overlap_floor=available + 1024**4,
            growth_bytes=0,
            reclaim=reclaims.append,
        )
    assert len(reclaims) == 1 and reclaims[0] >= available + 1024**4
    # An older run still waits (its ticket is held): the free slot is its.
    queue = tmp_path / "trunk-worker.queue"
    older, older_handle = host_capacity._take_ticket(queue, 0, arrival_ns=25)
    with pytest.raises(FileLockTimeout):
        trunk_loop._acquire_worker_slot(
            tmp_path,
            locks,
            overlap_floor=0,
            growth_bytes=0,
            purpose=cross_run.FarmPurpose.EXEC,
            arrival_ns=30,
        )
    host_capacity._drop_ticket(older, older_handle)
    # A younger landing outranks an older exec.
    landing, landing_handle = host_capacity._take_ticket(queue, 0, arrival_ns=40)
    with pytest.raises(FileLockTimeout):
        trunk_loop._acquire_worker_slot(
            tmp_path,
            locks,
            overlap_floor=0,
            growth_bytes=0,
            purpose=cross_run.FarmPurpose.EXEC,
            arrival_ns=30,
        )
    host_capacity._drop_ticket(landing, landing_handle)
    # After the finite priority window a new landing cannot pass postsubmit.
    late, late_handle = host_capacity._take_ticket(queue, 0, arrival_ns=61_000_000_000)
    third = trunk_loop._acquire_worker_slot(
        tmp_path,
        locks,
        overlap_floor=0,
        growth_bytes=0,
        purpose=cross_run.FarmPurpose.POSTSUBMIT,
        arrival_ns=30,
    )
    host_capacity._drop_ticket(late, late_handle)
    assert third.lock.registry_key == first.lock.registry_key
    assert third.index == first.index
    _release_file_lock(second.lock)
    _release_file_lock(third.lock)
    # A lone writer must reach the collector even below the overlap floor.
    lone = trunk_loop._acquire_worker_slot(
        tmp_path,
        locks,
        purpose=cross_run.FarmPurpose.POSTSUBMIT,
        arrival_ns=50,
        overlap_floor=available + 1024**4,
        growth_bytes=available + 1024**4,
    )
    # Its declared growth is charged before Cargo writes any of it, so a
    # second build cannot overlap on free space the first will consume.
    with pytest.raises(FileLockTimeout, match="farm admission refused"):
        trunk_loop._acquire_worker_slot(
            tmp_path,
            locks,
            purpose=cross_run.FarmPurpose.LANDING,
            arrival_ns=51,
            overlap_floor=1,
            growth_bytes=0,
        )
    # Precheck 59d5116e (2026-12-13): 44,876,029,952 bytes free beside a
    # post-submit. Charged the cold 20 GiB, the precheck needed 48.3 GB.
    # Charged the measured 2,165,084,160, both builds fit.
    headroom = 25 * 1024**3
    free = 44_876_029_952
    monkeypatch.setattr(
        trunk_loop, "disk_usage", lambda _path: SimpleNamespace(free=free)
    )
    assert lone.index is not None
    trunk_loop._slot_growth_path(locks[lone.index]).write_text(
        str(20 * 1024**3), encoding="ascii"
    )
    with pytest.raises(FileLockTimeout, match="farm admission refused"):
        trunk_loop._acquire_worker_slot(
            tmp_path,
            locks,
            purpose=cross_run.FarmPurpose.PRECHECK,
            arrival_ns=52,
            overlap_floor=headroom + 20 * 1024**3,
            growth_bytes=20 * 1024**3,
        )
    # An idle slot's state with no writer ends under the probe, before free
    # space is read (2026-12-14: a precheck was refused 364 MB short beside
    # a 58 GB leftover slot target that only an admitted run retired).
    retired: list[int] = []

    def retire(index: int) -> None:
        nonlocal free
        retired.append(index)
        free += 58 * 10**9

    freed = trunk_loop._acquire_worker_slot(
        tmp_path,
        locks,
        purpose=cross_run.FarmPurpose.PRECHECK,
        arrival_ns=52,
        overlap_floor=headroom + 20 * 1024**3,
        growth_bytes=20 * 1024**3,
        retire_idle=retire,
    )
    assert retired and freed.index in retired and freed.index != lone.index
    _release_file_lock(freed.lock)
    free = 44_876_029_952
    trunk_loop.record_run_growth(tmp_path, free + 2_165_084_160)
    measured = trunk_loop.measured_run_growth(tmp_path)
    assert measured == 2_165_084_160
    trunk_loop._slot_growth_path(locks[lone.index]).write_text(
        str(measured), encoding="ascii"
    )
    beside = trunk_loop._acquire_worker_slot(
        tmp_path,
        locks,
        purpose=cross_run.FarmPurpose.PRECHECK,
        arrival_ns=53,
        overlap_floor=headroom + measured,
        growth_bytes=measured,
    )
    assert beside.index not in (None, lone.index)
    _release_file_lock(beside.lock)
    _release_file_lock(lone.lock)


@pytest.mark.parametrize("stalled", [False, True])
@pytest.mark.parametrize("active_slots", [1, 4])
def test_farm_collection_keeps_foreign_locks_and_stops_at_measured_headroom(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], stalled: bool, active_slots: int
) -> None:
    from contextlib import ExitStack
    from dataclasses import replace

    from molt.artifact_index import record_artifact
    from molt.checkout_state import LAST_USE_STAMP
    from molt.file_locks import _release_file_lock, _try_acquire_file_lock

    host = cross_run.Host(
        name="farm",
        target="aarch64-unknown-linux-gnu",
        transport="ssh",
        os=cross_run.HostOS.LINUX,
        custody_root=str(tmp_path),
        remote_dir=str(tmp_path),
        max_workers=4,
    )
    locks = trunk_loop.worker_slot_locks(host)
    targets = []
    records = []
    for slot, lock in enumerate(locks):
        root = trunk_loop.slot_cargo_target(tmp_path, slot)
        root.mkdir(parents=True)
        (root / "payload").write_bytes(b"warm target")
        age = time.time() - (5 - slot) * 86400
        record = record_artifact(root, root=root.parent.parent, lease=None, used_at=age)
        assert record is not None
        os.utime(root / "payload", (age, age))
        os.utime(root, (age, age))
        lock.touch()
        targets.append(root)
        records.append(record)

    # A Cargo use can renew the target's stamp after the record was written.
    newer_target_use = targets[3] / LAST_USE_STAMP
    newer_target_use.touch()
    before_slot_two = time.time() - 4 * 86400
    os.utime(records[3].index.record_path(records[3].key), (before_slot_two,) * 2)

    def collect() -> None:
        def measure(_: Path) -> int:
            return 0 if stalled or targets[2].exists() else 1 << 30

        trunk_loop.collect_farm_targets(
            replace(host, max_workers=active_slots),
            required_free_bytes=1 << 20,
            measure_free=measure,
        )

    def hold(stack: ExitStack, path: Path) -> None:
        lock = _try_acquire_file_lock(path)
        assert lock is not None
        stack.callback(_release_file_lock, lock)

    with ExitStack() as held:
        hold(held, locks[0])
        hold(held, records[1].index.lock_path(records[1].key))
        with ExitStack() as competing:
            hold(competing, tmp_path / "storage-collector.lock")
            collect()
            assert capsys.readouterr().out == "farm: collector already running\n"
            assert all(target.exists() for target in targets)
        collect()

    assert [target.is_dir() for target in targets] == [True, True, False, True]
    output = capsys.readouterr().out
    assert "slot 0 skipped: slot in use" in output
    assert "record-held" in output
    assert ("collector stopped after low reclamation gain" in output) is stalled
    assert f"free bytes before=0 after={0 if stalled else 1 << 30}" in output


@pytest.mark.skipif(sys.platform != "linux", reason="the Linux farm inherits a flock")
def test_worker_reclaims_superseded_units_in_its_own_locked_slot(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from molt import artifact_index, disk_capacity
    from molt.file_locks import _release_file_lock, _try_acquire_file_lock

    host = cross_run.Host(
        name="farm",
        target="aarch64-unknown-linux-gnu",
        transport="ssh",
        os=cross_run.HostOS.LINUX,
        custody_root=str(tmp_path),
        remote_dir=str(tmp_path),
        max_workers=1,
        lima_vm="farm",
    )
    monkeypatch.setattr(
        trunk_loop,
        "discard_lima_free_blocks",
        lambda _: pytest.fail("guest pressure requested a backing discard"),
    )
    target = trunk_loop.slot_cargo_target(tmp_path, 0)
    profile = target / "dev-fast"
    profile.mkdir(parents=True)
    cargo = profile / ".cargo-build-lock"
    cargo.touch()
    (profile / ".cargo-artifact-lock").touch()
    record = artifact_index.record_artifact(
        target, root=target.parent.parent, lease=None, used_at=time.time()
    )
    assert record is not None

    def unit(
        tag: str,
        used: float,
        role: Literal[
            "lib-molt_backend", "test-lib-molt_backend", "lib-molt_ir"
        ] = "lib-molt_backend",
        package: Literal["molt-backend", "molt-ir"] = "molt-backend",
    ) -> Path:
        path = profile / "build" / package / (tag * 16)
        fp, out = path / "fingerprint", path / "out"
        fp.mkdir(parents=True)
        out.mkdir()
        dep = fp / ("dep-" + role)
        dep.touch()
        (fp / role).write_text("0123456789abcdef", encoding="utf-8")
        (fp / "invoked.timestamp").touch()
        (fp / (role + ".json")).write_text(
            json.dumps(
                {
                    "target": 8,
                    "path": 2,
                    "profile": 5,
                    "compile_kind": 0,
                    "local": [
                        {
                            "CheckDepInfo": {
                                "dep_info": dep.relative_to(target).as_posix(),
                                "fingerprint": "mtime",
                            }
                        }
                    ],
                }
            ),
            encoding="utf-8",
        )
        for suffix in (".d", ".rlib"):
            (out / f"molt_backend-{path.name}{suffix}").write_bytes(b"compiled")
        for item in (*fp.iterdir(), *out.iterdir(), fp, out, path):
            os.utime(item, (used, used))
        return path

    old = unit("a", 3)
    newer = unit("b", 4)
    test = unit("c", 1, "test-lib-molt_backend")
    uncertain = unit("d", 1)
    (uncertain / "fingerprint" / "other.json").touch()
    recent = unit("e", 1)
    os.utime(next((recent / "out").glob("*.rlib")), (time.time(), 1))
    latest = unit("f", time.time())
    linked = old.parent / ("0" * 16)
    linked.symlink_to(old, target_is_directory=True)
    goal = disk_capacity.reclaim_target_bytes({})
    free = disk_capacity.minimum_headroom_bytes({}) + 1
    monkeypatch.setattr(
        disk_capacity,
        "_default_measure_free_bytes",
        lambda _: free if old.exists() else goal,
    )
    slot = trunk_loop._acquire_worker_slot(
        tmp_path,
        trunk_loop.worker_slot_locks(host),
        overlap_floor=0,
        growth_bytes=0,
        purpose=cross_run.FarmPurpose.EXEC,
        arrival_ns=10,
    )
    try:

        def admit() -> None:
            trunk_loop.require_worker_capacity(
                host,
                trunk_loop._REPO_ROOT,
                tmp_path,
                target,
                {},
                held_slot_fd=slot.lock.file.fileno(),
            )

        lock = _try_acquire_file_lock(cargo)
        assert lock is not None
        try:
            admit()
            assert old.is_dir()
            free = disk_capacity.minimum_headroom_bytes({}) - 1
            with pytest.raises(disk_capacity.DiskCapacityError):
                admit()
            assert old.is_dir()
        finally:
            _release_file_lock(lock)
        # The supervising worker still owns the slot. A peer cannot take it.
        trunk_loop.collect_farm_targets(host, required_free_bytes=goal, proactive=True)
        assert old.is_dir()
        admit()
        assert not old.exists() and linked.is_symlink()
        assert all(path.is_dir() for path in (newer, test, uncertain, recent, latest))

        # Under the watermark but above the floor, even an exhausted slice
        # finishes one whole package. A busy first package cannot starve the
        # other on the next admission. Keep an ambiguous unit in both passes.
        free = disk_capacity.minimum_headroom_bytes({}) + 1
        other = unit("1", 2, "lib-molt_ir", "molt-ir")
        survivor = unit("2", time.time(), "lib-molt_ir", "molt-ir")
        monkeypatch.setattr(artifact_index, "_ADMISSION_UNIT_SLICE_S", 0.0)
        monkeypatch.setattr(
            disk_capacity, "_default_measure_free_bytes", lambda _: free
        )
        # Explicit recovery after earlier collectors restored the floor
        # must not scan every package or evict a complete warm target.
        trunk_loop.collect_farm_targets(
            host,
            required_free_bytes=goal,
            environ={},
            held_slot_fd=slot.lock.file.fileno(),
        )
        assert newer.exists() != other.exists()
        admit()
        assert not newer.exists() and not other.exists()
        # The same zero slice must never hide a recoverable disk shortage.
        first = unit("3", 1)
        second = unit("4", 2, "lib-molt_ir", "molt-ir")
        free = disk_capacity.minimum_headroom_bytes({}) - 1
        trunk_loop.collect_farm_targets(
            host,
            required_free_bytes=goal,
            environ={},
            held_slot_fd=slot.lock.file.fileno(),
        )
        assert not first.exists() and not second.exists()
        # A hard shortfall can end halfway through the same lookup.
        # Do not keep draining the warm target toward the high watermark.
        first = unit("5", 1)
        second = unit("6", 2, "lib-molt_ir", "molt-ir")
        monkeypatch.setattr(
            disk_capacity,
            "_default_measure_free_bytes",
            lambda _: free if first.exists() else free + 1,
        )
        admit()
        assert not first.exists() and second.is_dir()

        assert all(
            path.is_dir() for path in (survivor, test, uncertain, recent, latest)
        )
        assert _try_acquire_file_lock(trunk_loop.worker_slot_locks(host)[0]) is None
    finally:
        _release_file_lock(slot.lock)


@pytest.mark.parametrize("above_floor", [True, False])
def test_farm_shortfall_retires_old_compiler_partition_before_the_target(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, above_floor: bool
) -> None:
    from molt import disk_capacity
    from molt.artifact_index import record_artifact

    monkeypatch.setattr(
        "molt.artifact_index.retire_superseded_units",
        lambda *args, **kwargs: pytest.fail("avoidable cold unit search"),
    )
    host = cross_run.Host(
        name="farm",
        target="aarch64-unknown-linux-gnu",
        transport="ssh",
        os=cross_run.HostOS.LINUX,
        custody_root=str(tmp_path),
        remote_dir=str(tmp_path),
        max_workers=1,
    )
    target = trunk_loop.slot_cargo_target(tmp_path, 0)
    old = target / ".molt-toolchains" / ("a" * 64)
    current = target / ".molt-toolchains" / ("b" * 64)
    for path in (old, current):
        path.mkdir(parents=True)
        (path / "object").write_bytes(b"compiled bytecode")
    os.utime(old / "object", (1, 1))
    os.utime(old, (1, 1))
    trunk_loop.worker_slot_locks(host)[0].touch()
    assert (
        record_artifact(
            target, root=target.parent.parent, lease=None, used_at=time.time()
        )
        is not None
    )

    free = disk_capacity.minimum_headroom_bytes({}) + (1 if above_floor else -1)
    goal = disk_capacity.reclaim_target_bytes({})

    def measure(path: Path) -> int:
        # Only the farm custody root is short. The checkout's toolchain root
        # lies on whatever volume the test host puts it.
        low = old.exists() and path.resolve().is_relative_to(tmp_path.resolve())
        return free if low else goal

    # A Darwin test host would otherwise admit the low raw measurement through
    # its own important-usage estimate, which a Linux farm host never takes.
    for measurement in ("_default_measure_free_bytes", "_darwin_important_usage_bytes"):
        monkeypatch.setattr(disk_capacity, measurement, measure)
    trunk_loop.require_worker_capacity(
        host, trunk_loop._REPO_ROOT, tmp_path, target, {}
    )
    assert not old.exists()
    assert current.is_dir() and target.is_dir()


def test_farm_shortfall_reclaims_an_idle_shared_stdlib_generation_without_sizing(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from molt import cache_eviction
    from molt.default_paths import shared_stdlib_cache_entry
    from molt.file_locks import _release_file_lock, _try_acquire_file_lock

    host = cross_run.Host(
        name="farm",
        target="aarch64-unknown-linux-gnu",
        transport="ssh",
        os=cross_run.HostOS.LINUX,
        custody_root=str(tmp_path),
        remote_dir=str(tmp_path),
        checkout=str(tmp_path),
    )
    cache = tmp_path / ".molt_cache"
    old, held_lock = shared_stdlib_cache_entry(cache, "a" * 64)
    expired, _ = shared_stdlib_cache_entry(cache, "b" * 64)
    used, _ = shared_stdlib_cache_entry(cache, "c" * 64)
    for days, root in [(4, old), (3, expired), (2, used)]:
        root.mkdir(parents=True)
        (root / "stdlib.a").write_bytes(b"archive")
        idle = time.time() - days * 86400
        os.utime(root, (idle, idle))
    cache_eviction.refresh_cache_entry_recency(used)

    def no_size_walk(_path: Path) -> int:
        pytest.fail("farm reclamation must measure free space without sizing archives")

    monkeypatch.setattr(cache_eviction, "_entry_size_bytes", no_size_walk)
    handle = _try_acquire_file_lock(held_lock)
    assert handle is not None
    try:
        trunk_loop.collect_farm_targets(
            host,
            required_free_bytes=1 << 20,
            measure_free=lambda _: 0 if expired.exists() else 1 << 30,
            environ={"MOLT_CACHE": str(cache)},
        )
    finally:
        _release_file_lock(handle)
    assert old.is_dir() and used.is_dir()
    assert not expired.exists()


def test_farm_shortfall_trims_idle_build_records(tmp_path: Path) -> None:
    from molt.build_record import record_path, transient_root

    host = cross_run.Host(
        name="farm",
        target="aarch64-unknown-linux-gnu",
        transport="ssh",
        os=cross_run.HostOS.LINUX,
        custody_root=str(tmp_path),
        remote_dir=str(tmp_path),
        checkout=str(tmp_path),
    )
    cache = tmp_path / ".molt_cache"
    idle = record_path(cache, "a" * 64)
    active = record_path(cache, "b" * 64)
    transient = transient_root(cache) / "build-worker"
    for path in (idle, active, transient):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(b"build data")
    os.utime(idle, (1, 1))
    os.utime(transient, (1, 1))

    trunk_loop.collect_farm_targets(
        host,
        required_free_bytes=1 << 20,
        measure_free=lambda _: 0 if idle.exists() else 1 << 30,
        environ={"MOLT_CACHE": str(cache)},
    )
    assert not idle.exists()
    assert active.exists() and transient.exists()


@pytest.mark.skipif(os.name == "nt", reason="CPython POSIX bytecode mirror")
def test_farm_shortfall_retires_bytecode_only_for_absent_worktrees(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from molt import uv_environment

    host = cross_run.Host(
        name="farm",
        target="aarch64-unknown-linux-gnu",
        transport="ssh",
        os=cross_run.HostOS.LINUX,
        custody_root=str(tmp_path),
        remote_dir=str(tmp_path),
        checkout=str(tmp_path / "molt-src"),
    )
    store = tmp_path / "python-environments"
    monkeypatch.setattr(uv_environment, "environments_root", lambda *_args: store)
    prefix = uv_environment.bytecode_prefix(store / "python")
    worktrees = tmp_path / "worktrees"
    live_checkout = worktrees / "live"
    live_checkout.mkdir(parents=True)
    live = prefix.joinpath(*live_checkout.parts[1:], "old-package")
    dead = prefix.joinpath(*worktrees.parts[1:], "dead")
    foreign = prefix.joinpath(*tmp_path.parts[1:], "another-source")
    for path in (live, dead, foreign):
        path.mkdir(parents=True)
        (path / "entry.pyc").write_bytes(b"bytecode")

    trunk_loop.collect_farm_targets(
        host,
        required_free_bytes=1 << 20,
        measure_free=lambda _: 0 if dead.exists() else 1 << 30,
    )
    assert not dead.exists()
    assert live.exists() and foreign.exists()


def test_farm_scratch_reclamation_uses_closed_run_owners_and_usage_records(
    tmp_path: Path,
) -> None:
    from molt.checkout_state import (
        LAST_USE_STAMP,
        CheckoutOwner,
        checkout_state_use,
        scratch_state_root,
    )
    from molt.dx import ARTIFACT_ROOT_ENV

    custody = tmp_path.resolve()
    host = cross_run.Host(
        name="farm",
        target="aarch64-unknown-linux-gnu",
        transport="ssh",
        os=cross_run.HostOS.LINUX,
        custody_root=str(custody),
        checkout=str(custody / "molt-src"),
        remote_dir=str(custody / "tmp" / "trunk-loop"),
    )
    live, retired = (
        Path(trunk_loop.host_paths(host, token * 32)[0]) for token in ("a", "b")
    )
    live.mkdir(parents=True)
    foreign = custody / "worktrees" / ("lane-" + "c" * 32)
    container = custody / "tmp"
    roots = [
        scratch_state_root(container, owner=owner) for owner in (live, retired, foreign)
    ]
    idle = time.time() - 86400
    for root in roots:
        (root / "payload").write_text("scratch", encoding="utf-8")
        os.utime(root / LAST_USE_STAMP, (idle, idle))
    kept_live, old, kept_foreign = roots
    trunk_loop.collect_farm_targets(
        host,
        required_free_bytes=1 << 20,
        measure_free=lambda _: 0 if old.exists() else 1 << 30,
    )
    assert kept_live.is_dir() and kept_foreign.is_dir()
    assert not old.exists()
    with checkout_state_use([(kept_live, CheckoutOwner(live, "scratch"))]):
        trunk_loop.release_farm_run_scratch(live, {ARTIFACT_ROOT_ENV: str(custody)})
        assert kept_live.is_dir()
    trunk_loop.release_farm_run_scratch(live, {ARTIFACT_ROOT_ENV: str(custody)})
    assert not kept_live.exists() and kept_foreign.is_dir()


def test_farm_host_temp_reclaims_closed_guard_scratch_only(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from molt import dx, temporary_artifacts as scratch

    custody = tmp_path / "farm"
    checkout = custody / "molt-src"
    checkout.mkdir(parents=True)
    base = tmp_path / "shm"
    base.mkdir()
    monkeypatch.setattr(dx, "SHARED_MEMORY_ROOT", base)
    host = cross_run.Host(
        "farm",
        "aarch64-unknown-linux-gnu",
        "ssh",
        custody_root=str(custody),
        checkout=str(checkout),
    )
    unowned = base / "molt-unowned"
    unowned.mkdir()
    environment = {
        dx.ARTIFACT_ROOT_ENV: str(custody),
        dx.SCRATCH_STORAGE_ENV: f"disk:{base}",
        "MOLT_MEMORY_GUARD_TOKEN": "a" * 32,
        "MOLT_MEMORY_GUARD_MARKER": str(custody / "guard.json"),
    }
    leased = scratch.acquire_guard_scratch(checkout, environment)
    (leased.target / "payload").write_bytes(b"scratch")
    try:
        trunk_loop.reclaim_farm_host_temp(host, custody)
        assert (leased.target / "payload").read_bytes() == b"scratch"
        scratch.finish_guard_scratch(
            leased,
            closed=True,
            success=False,
            evidence={"authority": "fixture", "child_returncode": 1},
            timings=scratch.ScratchFinalizationTimings(),
        )
    finally:
        leased.release()
    assert leased.generation.is_dir()
    trunk_loop.reclaim_farm_host_temp(host, custody)
    assert not leased.generation.exists()
    assert unowned.is_dir()


def test_wsl_capacity_credits_the_images_own_slack(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """A guest build's room on the Windows drive is the drive's free space plus
    the bytes the dynamic image already holds that ext4 does not use: freed
    blocks are reused inside the image (2026-11-29: C: alone refused every
    run while the image held 23 GB of slack). Other paths measure as usual."""
    import os
    from molt import disk_capacity
    from tools import trunk_loop

    drive = tmp_path / "c"
    image = drive / "Molt" / "wsl" / "guest" / "ext4.vhdx"
    image.parent.mkdir(parents=True)
    stats = os.statvfs(tmp_path)
    used = (stats.f_blocks - stats.f_bfree) * stats.f_frsize
    slack = 10 << 30
    with image.open("wb") as handle:
        handle.truncate(used + slack)  # sparse: the length is the allocation
    # Compare each result with the same observation used by the probe.
    # Parallel jobs can allocate blocks between two successive stat calls.
    observed: dict[Path, int] = {}
    read_free = disk_capacity._default_measure_free_bytes

    def observe(path: Path) -> int:
        observed[path] = read_free(path)
        return observed[path]

    monkeypatch.setattr(disk_capacity, "_default_measure_free_bytes", observe)
    measure = trunk_loop.wsl_host_room(
        r"C:\Molt\wsl\guest\ext4.vhdx", guest_root=tmp_path, mount_root=tmp_path
    )
    credited = measure(drive) - observed[drive]
    assert abs(credited - slack) < (1 << 30)
    assert measure(tmp_path) == observed[tmp_path]


def test_the_retirement_sweep_resolves_runs_that_lost_their_collector(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """A landing whose collector lease is free is cancelled. Postsubmit and
    detached measurements remain collectable. A launched run is collected
    once without waiting ORPHANED_RUN_AGE after its launch, and left
    alone before it (2026-11-29: 39 orphaned worktrees filled the farm's disk;
    2026-11-30: an orphan held a farm worker slot for 90 minutes). A
    preparing run whose starter lease is free and that never tried a launch
    is abandoned and retired; a live starter or a tried launch keeps it."""
    from datetime import UTC, datetime, timedelta

    from molt import dx
    from tools import trunk_loop

    now = datetime(2026, 11, 30, tzinfo=UTC)
    runs = tmp_path / "evidence" / "trunk-loop" / "c0ffee" / "farm" / "runs"
    states = {
        "old": ("launched", now - timedelta(hours=13)),
        "young": ("launched", now - timedelta(hours=1)),
        "done": ("collected", now - timedelta(hours=30)),
        "leased": ("launched", now - timedelta(minutes=5)),
        "orphan": ("launched", now - timedelta(minutes=5)),
        "attached": ("launched", now - timedelta(minutes=5)),
        "postsubmit": ("launched", now - timedelta(minutes=5)),
        "polled": ("launched", now - timedelta(minutes=5)),
        "stillborn": ("preparing", now - timedelta(minutes=5)),
        "starting": ("preparing", now - timedelta(minutes=5)),
        "launching": ("preparing", now - timedelta(minutes=5)),
    }
    for run_id, (state, created) in states.items():
        (runs / run_id).mkdir(parents=True)
        record = {
            "schema": trunk_loop.SCHEMA,
            "run_id": run_id,
            "state": state,
            "created_at": created.isoformat(),
        }
        if state == "launched" or run_id == "launching":
            record["launch_attempted_at"] = created.isoformat()
        if run_id in {"orphan", "attached", "postsubmit"}:
            purpose = (
                cross_run.FarmPurpose.POSTSUBMIT
                if run_id == "postsubmit"
                else cross_run.FarmPurpose.LANDING
            )
            record["landing"] = {"purpose": purpose.value}
        (runs / run_id / "run.json").write_text(json.dumps(record), encoding="utf-8")
        marker = trunk_loop._open_run_marker(runs / run_id / "run.json")
        marker.parent.mkdir(parents=True, exist_ok=True)
        marker.write_text(f"c0ffee/farm/runs/{run_id}/run.json", encoding="utf-8")
    collected: list[str] = []
    cancelled: list[str] = []
    retired: list[str] = []
    leases = {
        ("leased", trunk_loop.COLLECTOR_LEASE): True,
        ("orphan", trunk_loop.COLLECTOR_LEASE): False,
        ("attached", trunk_loop.COLLECTOR_LEASE): False,
        ("postsubmit", trunk_loop.COLLECTOR_LEASE): False,
        ("polled", trunk_loop.COLLECTOR_LEASE): False,
        ("stillborn", trunk_loop.STARTER_LEASE): False,
        ("starting", trunk_loop.STARTER_LEASE): True,
        ("launching", trunk_loop.STARTER_LEASE): False,
    }

    def cancel(record_path: Path, *, reason: str) -> str:
        record = json.loads(record_path.read_text(encoding="utf-8"))
        cancelled.append(record["run_id"])
        record["state"] = "cancelled"
        record_path.write_text(json.dumps(record), encoding="utf-8")
        return "cancelled"

    def collect(record_path: Path, *, wait: bool) -> int:
        assert wait is False
        record = json.loads(record_path.read_text(encoding="utf-8"))
        collected.append(record["run_id"])
        record["state"] = "vanished"
        record_path.write_text(json.dumps(record), encoding="utf-8")
        raise trunk_loop.WorkerVanished("gone")

    def retire(
        record_path: Path,
        record: dict,
        *,
        inventory: tuple[cross_run.Host, ...] | None = None,
    ) -> str:
        retired.append(record["run_id"])
        return "retired"

    monkeypatch.setattr(dx, "artifact_root", lambda repo: tmp_path)
    monkeypatch.setattr(trunk_loop, "collect", collect)
    monkeypatch.setattr(trunk_loop, "_cancel_leased", cancel)
    monkeypatch.setattr(
        trunk_loop,
        "collector_alive",
        lambda record_path, lease=trunk_loop.COLLECTOR_LEASE: leases.get(
            (record_path.parent.name, lease)
        ),
    )
    monkeypatch.setattr(trunk_loop, "retire_remote_run", retire)
    attached = runs / "attached" / "run.json"
    # This collector took the lease after the sweep's free-lease observation.
    with trunk_loop.collector_lease(attached):
        trunk_loop.retire_terminal_runs("farm", repo=tmp_path, now=now)

    assert collected == ["old"]
    assert cancelled == ["orphan"]
    assert not attached.with_name(trunk_loop.CANCEL_REQUEST).exists()
    assert sorted(retired) == ["done", "old", "orphan", "stillborn"]
    stillborn = json.loads((runs / "stillborn" / "run.json").read_text("utf-8"))
    assert stillborn["state"] == "abandoned"
    for kept in ("starting", "launching"):
        record = json.loads((runs / kept / "run.json").read_text("utf-8"))
        assert record["state"] == "preparing"


def test_a_waiting_collector_survives_an_unreachable_host(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """A failed observation says nothing about a detached run. 2026-12-08: one
    dropped SSH read cancelled a landing 18 minutes into its farm gates."""
    from tools import cross_run

    calls: list[int] = []

    def observe(*_args: object, **_kwargs: object) -> tuple[None, dict[str, str]]:
        calls.append(1)
        if len(calls) == 1:
            raise cross_run.HostUnreachable("fixture: Read from remote host")
        return None, {"commit": "other", "run_id": "r"}

    host = SimpleNamespace(os=cross_run.HostOS.MACOS)
    monkeypatch.setattr(trunk_loop, "transfer_for_record", lambda record: (host, None))
    monkeypatch.setattr(trunk_loop, "observe", observe)
    monkeypatch.setattr(trunk_loop, "UNREACHABLE_POLL_S", 0)
    record = {"run_id": "r", "commit": "c", "worker": None}
    with pytest.raises(trunk_loop.ResultRefused, match="does not bind this run"):
        trunk_loop._collect_live(Path("unused"), record, wait=True)
    assert len(calls) == 2


def test_cancel_closes_a_run_whose_finished_result_is_refused(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """A stopped landing cancels its run; when the worker already finished
    and collection refuses its result, the run still closes and retires.
    2026-12-07: two such runs stayed launched, and later starts spent 35 s
    and 36 s collecting them."""
    record_path = tmp_path / "run.json"
    record_path.write_text(
        json.dumps({"run_id": "r", "state": "launched", "worker": None}),
        encoding="utf-8",
    )
    retired: list[str] = []
    collect_live = trunk_loop._collect_live

    def refuse(record_path: Path, record: dict) -> int:
        raise trunk_loop.ResultRefused(
            "collected proof receipt has different or dirty source"
        )

    host = SimpleNamespace(os=cross_run.HostOS.MACOS)
    monkeypatch.setattr(trunk_loop, "transfer_for_record", lambda record: (host, None))
    monkeypatch.setattr(trunk_loop, "observe", lambda *_a: (None, {"status": "x"}))
    monkeypatch.setattr(trunk_loop, "_collect_live", refuse)
    monkeypatch.setattr(
        trunk_loop,
        "retire_remote_run",
        lambda record_path, record: retired.append(record["run_id"]),
    )

    state = trunk_loop._cancel_leased(record_path, reason="landing stopped")

    record = json.loads(record_path.read_text(encoding="utf-8"))
    assert state is trunk_loop.RunState.CANCELLED
    assert record["state"] == "cancelled"
    assert record["cancelled"]["stopped"] is None
    assert "dirty source" in record["cancelled"]["result_refused"]
    assert retired == ["r"]

    # A transport fault is no refusal: the run stays launched to be retried.
    record_path.write_text(
        json.dumps({"run_id": "t", "state": "launched", "worker": None}),
        encoding="utf-8",
    )

    def short_pull(record_path: Path, record: dict) -> int:
        raise ValueError("collected result archive digest mismatch")

    monkeypatch.setattr(trunk_loop, "_collect_live", short_pull)
    with pytest.raises(ValueError, match="digest mismatch"):
        trunk_loop._cancel_leased(record_path, reason="landing stopped")
    assert json.loads(record_path.read_text(encoding="utf-8"))["state"] == "launched"
    assert retired == ["r"]

    # A corrupt receipt inside a digest-verified archive never changes on a
    # retry: the real collection refuses it, and the run closes.
    run_dir = tmp_path / "c" / "host" / "runs" / "v"
    run_dir.mkdir(parents=True)
    archive = run_dir / "results.zip"
    with zipfile.ZipFile(archive, "w") as payload:
        payload.writestr("landing/receipt.json", "{corrupt")
    terminal = {
        "commit": "c",
        "run_id": "v",
        "archive_sha256": trunk_loop.digest(archive),
        "status": "success",
        "cells": [{"id": "landing", "receipt": True}],
    }
    record_path = run_dir / "run.json"
    record_path.write_text(
        json.dumps(
            {
                "run_id": "v",
                "commit": "c",
                "cells": ["landing"],
                "state": "launched",
                "worker": None,
            }
        ),
        encoding="utf-8",
    )
    monkeypatch.setattr(trunk_loop, "observe", lambda *_a, **_k: (None, terminal))
    monkeypatch.setattr(trunk_loop, "_collect_live", collect_live)
    state = trunk_loop._cancel_leased(record_path, reason="landing stopped")
    record = json.loads(record_path.read_text(encoding="utf-8"))
    assert state is trunk_loop.RunState.CANCELLED
    assert "verified result archive refused" in record["cancelled"]["result_refused"]
    assert retired == ["r", "v"]


@pytest.mark.parametrize("archive", ["missing", "corrupt", "malformed-terminal"])
def test_cancel_closes_the_owned_service_when_the_terminal_archive_is_unusable(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, archive: str
) -> None:
    # The archive lease belongs to the evidence root above commit/host/runs/id.
    record_path = tmp_path / "c" / "host" / "runs" / "r" / "run.json"
    record_path.parent.mkdir(parents=True)
    stage = "/owned/molt-cross-" + "1" * 32
    record = {
        "run_id": "r",
        "commit": "c",
        "stage": stage,
        "state": "launched",
    }
    trunk_loop.write_json(record_path, record)
    remote_archive = tmp_path / "remote" / "results.zip"
    remote_archive.parent.mkdir()

    class Transport:
        remote_path = staticmethod(lambda name: str(remote_archive.with_name(name)))

        def stage_file_size(self, name: str) -> int:
            return remote_archive.with_name(name).stat().st_size

        def pull(self, name: str, destination: Path) -> None:
            destination.write_bytes(remote_archive.with_name(name).read_bytes())

        def shell_command(self, script: str, *, timeout: int = 60) -> str:
            if archive == "malformed-terminal":
                return "terminal\n{" if "systemctl" in script else "null\n{"
            return "present" if remote_archive.is_file() else "missing"

    host = SimpleNamespace(os=cross_run.HostOS.LINUX, is_windows=False)
    monkeypatch.setattr(
        trunk_loop, "transfer_for_record", lambda _r: (host, Transport())
    )
    terminal = {
        "commit": "c",
        "run_id": "r",
        "archive_sha256": "0" * 64,
        "status": "infrastructure",
        "cells": [],
    }
    if archive == "corrupt":
        remote_archive.write_bytes(b"original result")
        terminal["archive_sha256"] = trunk_loop.digest(remote_archive)
        remote_archive.write_bytes(b"corrupt result")
    if archive != "malformed-terminal":
        monkeypatch.setattr(
            trunk_loop, "observe_farm_service", lambda *_a, **_kw: (False, terminal)
        )
        monkeypatch.setattr(trunk_loop, "observe", lambda *_a: (None, terminal))
    with pytest.raises(ValueError, match="missing|digest mismatch|property name"):
        trunk_loop.collect(record_path)
    assert json.loads(record_path.read_text(encoding="utf-8"))["state"] == "launched"

    stopped = []
    monkeypatch.setattr(
        trunk_loop,
        "stop_farm_service",
        lambda _h, _t, r, **_kw: stopped.append(r["stage"]) or "owned.service",
    )
    assert trunk_loop.cancel(record_path, reason="explicit recovery") is (
        trunk_loop.RunState.CANCELLED
    )
    closed = json.loads(record_path.read_text(encoding="utf-8"))
    assert closed["state"] == "cancelled"
    assert closed["cancelled"]["stopped"] == "owned.service"
    assert stopped == [stage]


@pytest.mark.parametrize("reachable", [True, False])
def test_an_attached_farm_collector_acts_on_the_cancel_record(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, reachable: bool
) -> None:
    record_path = tmp_path / "run.json"
    trunk_loop.write_json(
        record_path,
        {
            "run_id": "r",
            "commit": "c",
            "stage": "/owned/stage",
            "state": "launched",
        },
    )
    host = SimpleNamespace(os=cross_run.HostOS.LINUX)
    monkeypatch.setattr(trunk_loop, "transfer_for_record", lambda _record: (host, None))
    monkeypatch.setattr(trunk_loop, "record_host", lambda _record: host)

    def observe(
        _transport: cross_run.SSHTransport, stage: object, *, wait_s: int
    ) -> tuple[bool, None]:
        assert stage == "/owned/stage"
        assert wait_s > 0
        assert trunk_loop.collector_alive(record_path) is True
        assert (
            trunk_loop.main(
                ["cancel", "--record", str(record_path), "--reason", "operator request"]
            )
            == 0
        )
        assert (
            json.loads(record_path.read_text(encoding="utf-8"))["state"] == "launched"
        )
        with pytest.raises(RuntimeError, match="another process holds collector.lock"):
            trunk_loop.collect(record_path, wait=False)
        return True, None

    def stop(
        _host: cross_run.Host,
        _transport: cross_run.SSHTransport,
        record: dict[str, object],
        *,
        admit_already_closed: bool,
    ) -> str:
        assert admit_already_closed
        assert trunk_loop.collector_alive(record_path) is True
        assert record["stage"] == "/owned/stage"
        if not reachable:
            raise OSError("farm unreachable")
        return "owned.service"

    monkeypatch.setattr(trunk_loop, "observe_farm_service", observe)
    monkeypatch.setattr(trunk_loop, "stop_farm_service", stop)
    monkeypatch.setattr(trunk_loop, "retire_remote_run", lambda *_args: None)
    expected = trunk_loop.RunCancelled if reachable else OSError
    with pytest.raises(expected):
        trunk_loop.collect(record_path)
    assert trunk_loop.collector_alive(record_path) is False
    record = json.loads(record_path.read_text(encoding="utf-8"))
    if reachable:
        assert record["state"] == "cancelled"
        assert record["cancelled"]["stopped"] == "owned.service"
        assert record["cancelled"]["reason"] == "operator request"
    else:
        assert record["state"] == "launched"


@pytest.mark.skipif(os.name == "nt", reason="POSIX farm shell")
@pytest.mark.parametrize("valid_bundle", [True, False])
def test_prepare_checkouts_batches_git_and_stops_on_failure(
    tmp_path: Path, valid_bundle: bool
) -> None:
    cross = trunk_loop.authorities()
    source, mirror = tmp_path / "local source", tmp_path / "remote objects"
    subject, controller = tmp_path / "worker source", tmp_path / "controller source"
    bundle = tmp_path / "source bundle"

    def git(*argv: str) -> str:
        return str(check_output_guarded_test_process(["git", *argv], text=True)).strip()

    git("init", str(source))
    git(
        "-C",
        str(source),
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=test@example.test",
        "commit",
        "--allow-empty",
        "-m",
        "source snapshot",
    )
    commit = git("-C", str(source), "rev-parse", "HEAD")
    git("init", "--bare", str(mirror))
    if valid_bundle:
        git("-C", str(source), "bundle", "create", str(bundle), "HEAD")
    else:
        bundle.write_bytes(b"invalid git bundle")

    commands: list[str] = []
    transfers: list[Path] = []

    def shell_command(script: str, *, timeout: int) -> str:
        commands.append(script)
        return str(
            check_output_guarded_test_process(
                ["/bin/sh", "-c", script], text=True, timeout=timeout
            )
        )

    host = cross.Host(
        "fixture",
        "x86_64-unknown-linux-gnu",
        "ssh",
        custody_root=str(tmp_path),
        checkout=str(mirror),
    )
    transport = SimpleNamespace(
        shell_command=shell_command,
        remote_path=lambda name: str(tmp_path / name),
        push=transfers.extend,
    )
    if valid_bundle:
        described = trunk_loop.prepare_checkouts(
            host,
            transport,
            bundle,
            commit,
            commit,
            str(subject),
            str(controller),
            then="echo described",
        )
        assert described == "described"
        assert git("-C", str(subject), "rev-parse", "HEAD") == commit
        assert git("-C", str(controller), "rev-parse", "HEAD") == commit
    else:
        with pytest.raises(subprocess.CalledProcessError):
            trunk_loop.prepare_checkouts(
                host,
                transport,
                bundle,
                commit,
                commit,
                str(subject),
                str(controller),
                then="echo described",
            )
        assert not subject.exists()
        assert not controller.exists()
    assert transfers == [bundle]
    assert len(commands) == 1
    if valid_bundle:
        later_subject, later_controller = (
            tmp_path / "other source",
            tmp_path / "other controller",
        )
        trunk_loop.prepare_checkouts(
            host,
            transport,
            None,
            commit,
            commit,
            str(later_subject),
            str(later_controller),
            then="echo described",
        )
        assert git("-C", str(later_subject), "rev-parse", "HEAD") == commit
        assert git("-C", str(later_controller), "rev-parse", "HEAD") == commit
        assert transfers == [bundle]
        assert len(commands) == 2


@pytest.mark.skipif(os.name == "nt", reason="POSIX farm shell")
@pytest.mark.parametrize("admit_already_closed", [False, True])
def test_cancel_requires_the_owned_service_before_sending_a_stop(
    tmp_path: Path,
    admit_already_closed: bool,
) -> None:
    import shlex

    nonce = "1" * 32
    stage = tmp_path / f"molt-cross-{nonce}"
    stage.mkdir()
    marker = stage / ".molt-owner"
    marker.write_text(nonce, encoding="ascii")
    description = tmp_path / "description"
    stopped = tmp_path / "stopped"
    loginctl = tmp_path / "loginctl"
    loginctl.write_text(
        f"#!/bin/sh\nprintf '%s\\n' {shlex.quote(str(tmp_path))}\n",
        encoding="utf-8",
    )
    loginctl.chmod(0o755)
    executable = tmp_path / "systemctl"
    executable.write_text(
        "#!/bin/sh\n"
        + f'case "$2" in show) cat {shlex.quote(str(description))};; '
        + f'stop) printf "%s" "$4" > {shlex.quote(str(stopped))};; esac\n',
        encoding="utf-8",
    )
    executable.chmod(0o755)

    class Transport:
        def shell_command(self, script: str, *, timeout: int) -> str:
            return run_custody_subject_process(
                ["/bin/sh", "-c", script],
                capture_output=True,
                text=True,
                encoding="utf-8",
                timeout=timeout,
                env={
                    **os.environ,
                    "PATH": str(tmp_path) + os.pathsep + os.environ["PATH"],
                },
                check=True,
            ).stdout

    host = cross_run.Host(
        name="farm",
        target="aarch64-unknown-linux-gnu",
        transport="ssh",
        os=cross_run.HostOS.LINUX,
    )
    transport = Transport()
    record = {"stage": str(stage), "nonce": nonce}
    description.write_text("ambiguous service", encoding="ascii")
    with pytest.raises(subprocess.CalledProcessError):
        trunk_loop.stop_farm_service(
            host, transport, record, admit_already_closed=admit_already_closed
        )
    assert not stopped.exists()

    service = trunk_loop.farm_service(str(stage))
    description.write_text(service, encoding="ascii")
    marker.write_text("foreign", encoding="ascii")
    with pytest.raises(subprocess.CalledProcessError):
        trunk_loop.stop_farm_service(
            host, transport, record, admit_already_closed=admit_already_closed
        )
    assert not stopped.exists()

    marker.write_text(nonce, encoding="ascii")
    assert (
        trunk_loop.stop_farm_service(
            host, transport, record, admit_already_closed=admit_already_closed
        )
        == service
    )
    assert stopped.read_text(encoding="ascii") == service


def test_a_collector_lease_dies_with_its_holder(tmp_path: Path) -> None:
    """The OS frees the lease when the collector exits by any path, SIGKILL
    included, so a free lease proves the collector is gone; a held lease
    refuses a second collector."""
    record = tmp_path / "run.json"
    record.write_text("{}", encoding="utf-8")
    assert trunk_loop.collector_alive(record) is None
    root = Path(trunk_loop.__file__).resolve().parents[1]
    holder = start_owned_test_process(
        [
            sys.executable,
            "-c",
            "import sys, time; sys.path.insert(0, sys.argv[1]); "
            "from pathlib import Path; from tools import trunk_loop; "
            "lease = trunk_loop.collector_lease(Path(sys.argv[2])); lease.__enter__(); "
            "print('held', flush=True); time.sleep(300)",
            str(root),
            str(record),
        ],
        stdout=subprocess.PIPE,
        text=True,
        encoding="utf-8",
    )
    try:
        assert holder.stdout.readline().strip() == "held"
        assert trunk_loop.collector_alive(record) is True
        with pytest.raises(RuntimeError, match="another process holds"):
            with trunk_loop.collector_lease(record):
                pass
        close_owned_test_process(holder)
        assert trunk_loop.collector_alive(record) is False
        with trunk_loop.collector_lease(record):
            pass
    finally:
        close_owned_test_process(holder)


def test_farm_request_launch_uses_the_inventory_it_routed_with(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from tomllib import TOMLDecodeError

    from tools import trunk_landing
    from tools.cross_run import FarmPurpose, HostOS

    inventory = tmp_path / "tools" / "cross_hosts.toml"
    inventory.parent.mkdir()
    inventory.write_text(
        '[[host]]\nname = "farm"\ntarget = "x86_64-unknown-linux-gnu"\n'
        'hostname = "farm.example"\nuser = "u"\nos = "linux"\n'
        'launcher = "posix-session"\nproof_cells = ["landing"]\n'
        'checkout = "/proof/molt-src"\ncustody_root = "/proof"\n'
        'remote_dir = "/proof/tmp"\ngate_purposes = ["landing"]\n',
        encoding="utf-8",
    )
    monkeypatch.delenv("PYTEST_CURRENT_TEST", raising=False)
    monkeypatch.delenv("MOLT_HOST_WORK_SLOT_HELD", raising=False)
    assert trunk_landing.farm_platform(tmp_path, FarmPurpose.LANDING) is HostOS.LINUX
    host = "farm"
    inventory.write_text("inventory changed during the run", encoding="utf-8")
    pinned = trunk_landing._pinned_hosts(inventory)
    assert trunk_loop.selected_host(
        pinned, host, ["landing"], landing=True
    ).checkout == ("/proof/molt-src")

    with pytest.raises(TOMLDecodeError):
        trunk_landing.farm_platform(tmp_path, FarmPurpose.LANDING)

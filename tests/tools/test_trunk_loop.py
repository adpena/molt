from __future__ import annotations

import json
import os
import shutil
import subprocess
import sys
import time
import zipfile
from collections.abc import Callable
from dataclasses import replace
from datetime import UTC, datetime, timedelta
from pathlib import Path
from types import SimpleNamespace

import pytest

from tests.process_guard_common import (
    check_output_guarded_test_process,
    close_owned_test_process,
    run_custody_subject_process,
    start_owned_test_process,
)
from tools import cross_run, trunk_loop
from tools.molt_dev_try_run import (
    PHASE_RECORD,
    PhaseObservation,
    PhaseRecord,
    TryPhase,
    TryPlace,
    TryRunClock,
)

CELLS = ("portability.queue.linux",)


def test_direct_farm_auto_workers_fit_live_memory(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from molt import host_capacity
    from tools.molt_dev_gates import cell_work_demand
    from tools.proof_plan import ProofCommand, ProofPlan

    cell = "portability.queue.windows"
    plan = ProofPlan.load()
    command = next(row for row in plan.commands if row.id == cell)
    root = plan.path.parent.parent
    budget = host_capacity.HostBudget(24, 32 << 30, 14 << 30)
    demand = cell_work_demand(command, root, 24)
    assert isinstance(host_capacity.admit(budget, demand, []), host_capacity.Lease)
    # A smaller share still has to hold the prerequisite backend build.
    below = host_capacity.HostBudget(24, 32 << 30, 7 << 30)
    assert isinstance(host_capacity.admit(below, demand, []), host_capacity.Refusal)
    fixed = ProofCommand(
        cell, {**command.data, "argv": [*command.data["argv"], "-n", "16"]}
    )
    assert isinstance(
        host_capacity.admit(budget, cell_work_demand(fixed, root, 24), []),
        host_capacity.Refusal,
    )

    monkeypatch.setattr(host_capacity, "host_work_dir", lambda *_: tmp_path)
    monkeypatch.setattr(host_capacity, "execution_cpu_count", lambda: 24)
    monkeypatch.setattr(host_capacity.HostBudget, "observe", lambda: budget)
    record = {
        "checkout": str(root),
        "run_id": "auto",
        "selection": {"commands": {cell: command.data}},
    }
    argv: list[str] = []
    child: dict[str, str] = {}
    with trunk_loop.cell_resources(
        record, cell, cross_run.FarmPurpose.EXEC, argv, child
    ):
        assert argv == ["--cpu-grant", "14"]
        assert child[host_capacity.MEMORY_SLICE_ENV] == str(14 << 30)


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


def test_lima_backs_only_concurrent_numbered_writers(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from molt.disk_capacity import BuildVolume, DiskCapacityError
    from tools.proof_plan import CargoTargetAccess

    volume = BuildVolume.at(tmp_path)
    monkeypatch.setattr(
        BuildVolume, "_lock", property(lambda dev: tmp_path / f"{dev.device}.lock")
    )
    host = cross_run.Host(
        "farm", "aarch64-unknown-linux-gnu", "ssh", lima_vm="farm", max_workers=2
    )
    commit = "1" * 40
    for i, size in enumerate((20, 10, 15, 4)):
        owner = f"20261210T000000Z-{i:032x}"
        volume.reserve_lima(
            commit, owner, tmp_path, size << 30, measure_free_bytes=lambda _: 100 << 30
        )
        if i == 3:
            continue  # No matching record. Charge it independently.
        trunk_loop.write_json(
            tmp_path / commit / host.name / "runs" / owner / "run.json",
            {
                "schema": trunk_loop.SCHEMA,
                "run_id": owner,
                "nonce": owner.partition("-")[2],
                "commit": commit,
                "host": {
                    "name": host.name,
                    "lima_vm": host.lima_vm,
                    "remote_dir": host.remote_dir,
                    "max_workers": host.max_workers,
                },
                "lima_backing_device": volume.device,
                "cells": list(CELLS),
                "state": "launched",
            },
        )

    def admit(access: CargoTargetAccess) -> None:
        pool = trunk_loop.lima_slot_pool(
            volume, tmp_path, host, trunk_loop.FarmDemand(access)
        )
        volume.lima_room(
            tmp_path,
            18 << 30,
            kind="cargo-target",
            pool=pool,
            measure_free_bytes=lambda _: 67 << 30,
        )

    admit(CargoTargetAccess.SHARED_CHILD)  # 25 + 20 + 18 + 4
    with pytest.raises(DiskCapacityError) as excess:
        admit(CargoTargetAccess.ISOLATED)
    assert excess.value.rejected[0].required_bytes == (25 + 20 + 15 + 4 + 18) << 30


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
            transport: object,
            stage: str,
            *,
            wait_s: int,
            fence_nonce: str,
            known: PhaseObservation | None,
        ) -> trunk_loop.FarmObservation:
            assert wait_s == 0 and known is None
            assert fence_nonce == nonce and stage == record["stage"]
            if closure in {"corrupt-results", "mismatched-terminal"}:
                return trunk_loop.FarmObservation(
                    False,
                    {
                        "run_id": first if closure == "corrupt-results" else second,
                        "commit": record["commit"],
                        "archive_sha256": "1" * 64,
                        "status": "infrastructure",
                    },
                    None,
                )
            return trunk_loop.FarmObservation(False, None, None)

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
    earliest projected finish, independently of which waiter polls first."""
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
        numbered=True,
        purpose=cross_run.FarmPurpose.EXEC,
        arrival_ns=10,
    )
    second = trunk_loop._acquire_worker_slot(
        tmp_path,
        locks,
        numbered=True,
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
            numbered=True,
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
    tests = [
        SelectedGate(("cargo", "test", "-p", name), ("cargo",))
        for name in ("one", "two")
    ]
    producer = SelectedGate(("cargo", "build"), ("cargo",))
    mixed = {
        "gates": gate_records([producer, *tests]),
        "gate_resources": [{"build_growth_bytes": size} for size in (30, 70, 40)],
    }
    # Cargo gates run one after another.
    assert trunk_loop.FarmDemand.selected(["landing"], mixed).backing_bytes(host) == 70
    # A comparison and two of the pytest sessions write at once.
    from tools.molt_dev_policy import LandingMode, changed_differential_gate

    sessions = [
        SelectedGate(("pytest", name), ("python", "cargo"), pytest=True)
        for name in ("one", "two", "three")
    ]
    compared = changed_differential_gate(["a.py"], LandingMode.PRESUBMIT)
    batch = {
        "gates": gate_records([compared, *sessions]),
        "gate_resources": [{"build_growth_bytes": size} for size in (30, 70, 40, 5)],
        "sessions": 2,
    }
    assert trunk_loop.FarmDemand.selected(["landing"], batch).backing_bytes(host) == 140
    assert 0 < demand.backing_bytes(host) < 25 * 1024**3
    light = trunk_loop._acquire_worker_slot(
        tmp_path,
        locks,
        purpose=cross_run.FarmPurpose.EXEC,
        arrival_ns=40,
        numbered=demand.shared,
    )
    assert light.index is None
    assert _try_acquire_file_lock(tmp_path / trunk_loop.RUN_LOCK) is None
    _release_file_lock(light.lock)
    post = trunk_loop._acquire_worker_slot(
        tmp_path,
        locks,
        purpose=cross_run.FarmPurpose.POSTSUBMIT,
        arrival_ns=41,
        numbered=False,
    )
    try:
        assert post.index is None
        assert _try_acquire_file_lock(tmp_path / trunk_loop.POSTSUBMIT_RUN_LOCK) is None
    finally:
        _release_file_lock(post.lock)
    request["gates"] += gate_records([SelectedGate(("cargo", "check"), ("cargo",))])
    assert trunk_loop.FarmDemand.selected(["landing"], request).shared
    _release_file_lock(first.lock)
    # An older run still waits (its ticket is held): the free slot is its.
    queue = tmp_path / "trunk-worker.queue"
    older, older_handle = host_capacity._take_ticket(queue, 0, arrival_ns=25)
    with pytest.raises(FileLockTimeout):
        trunk_loop._acquire_worker_slot(
            tmp_path,
            locks,
            numbered=True,
            purpose=cross_run.FarmPurpose.EXEC,
            arrival_ns=30,
        )
    host_capacity._drop_ticket(older, older_handle)
    # Even a private target cannot jump a comparison waiting on a live
    # product. The command-free collector can still free disk for either.
    from tools.proof_plan import CargoTargetAccess

    product = cross_run.FarmPurpose.EXEC
    isolated_build = trunk_loop.FarmDemand(CargoTargetAccess.ISOLATED)
    assert isolated_build.needs_admission(product)
    assert not trunk_loop.FarmDemand(
        CargoTargetAccess.NONE, reclaim_bytes=0
    ).needs_admission(product)
    guard = host_capacity.MemoryEnforcement.GUARD
    admission = trunk_loop.WorkerAdmission(
        tmp_path / "work", host_capacity.Demand(1, 1), 1, guard
    )
    landing, landing_handle = host_capacity._take_ticket(queue, 0, arrival_ns=40)
    for numbered in (True, False):
        with pytest.raises(FileLockTimeout, match="earlier ticket"):
            trunk_loop._acquire_worker_slot(
                tmp_path,
                locks,
                numbered=numbered,
                purpose=product,
                arrival_ns=30,
                admission=admission,
            )
    host_capacity._drop_ticket(landing, landing_handle)
    # A short job arriving 15 minutes into the queue can pass an hour of work.
    long, long_handle = host_capacity._take_ticket(
        queue, 0, arrival_ns=10, cost_seconds=3600
    )
    short = trunk_loop._acquire_worker_slot(
        tmp_path,
        locks,
        numbered=True,
        purpose=cross_run.FarmPurpose.EXEC,
        arrival_ns=900_000_000_000,
        cost_seconds=3,
    )
    _release_file_lock(short.lock)
    # Once the long job ages, even a one-second command must queue behind it.
    with pytest.raises(FileLockTimeout):
        trunk_loop._acquire_worker_slot(
            tmp_path,
            locks,
            numbered=True,
            purpose=cross_run.FarmPurpose.EXEC,
            arrival_ns=3600_000_000_000,
            cost_seconds=1,
        )
    host_capacity._drop_ticket(long, long_handle)
    # After the finite priority window a new landing cannot pass postsubmit.
    late, late_handle = host_capacity._take_ticket(queue, 0, arrival_ns=61_000_000_000)
    third = trunk_loop._acquire_worker_slot(
        tmp_path,
        locks,
        numbered=True,
        purpose=cross_run.FarmPurpose.POSTSUBMIT,
        arrival_ns=30,
    )
    host_capacity._drop_ticket(late, late_handle)
    assert third.lock.registry_key == first.lock.registry_key
    assert third.index == first.index
    _release_file_lock(second.lock)
    _release_file_lock(third.lock)

    # A live product grant cannot leave a queued precheck holding a slot.
    with host_capacity.host_work_slot(
        admission.work_dir,
        label="product",
        work=host_capacity.HostWorkClass.DEVELOPMENT,
        demand=host_capacity.Demand(1, 1),
        say=lambda _: None,
    ):
        with pytest.raises(FileLockTimeout):
            trunk_loop._acquire_worker_slot(
                tmp_path,
                locks,
                numbered=True,
                purpose=cross_run.FarmPurpose.PRECHECK,
                arrival_ns=50,
                admission=admission,
            )
        for path in locks:
            free = _try_acquire_file_lock(path)
            assert free is not None
            _release_file_lock(free)
    comparison = cross_run.FarmPurpose.PRECHECK
    assert isolated_build.needs_admission(comparison)

    def acquire(
        purpose: cross_run.FarmPurpose, numbered: bool
    ) -> trunk_loop.WorkerSlot:
        return trunk_loop._acquire_worker_slot(
            tmp_path,
            locks,
            numbered=numbered,
            purpose=purpose,
            arrival_ns=60,
            admission=admission,
        )

    # Keep the comparison visible before its first grant and between batches.
    for shared in (True, False):
        trial = acquire(comparison, shared)
        try:
            if shared:
                assert locks[0].read_text(encoding="utf-8").startswith("precheck ")
            else:
                assert trial.index is None
            for numbered in (True, False):
                with pytest.raises(FileLockTimeout):
                    acquire(product, numbered)
        finally:
            _release_file_lock(trial.lock)
    # Products resume after service closure. Private builds use no target.
    isolated = acquire(product, False)
    try:
        assert isolated.index is None
        assert _try_acquire_file_lock(tmp_path / trunk_loop.RUN_LOCK) is None
        with pytest.raises(FileLockTimeout, match="live service"):
            acquire(comparison, True)
    finally:
        _release_file_lock(isolated.lock)
    _release_file_lock(acquire(comparison, True).lock)


@pytest.mark.parametrize("proactive", [True, False])
def test_farm_shortfall_reclaims_an_idle_shared_stdlib_generation_without_sizing(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, proactive: bool
) -> None:
    from molt import cache_eviction, disk_capacity, dx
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
        env = {"MOLT_CACHE": str(cache)}
        if proactive:
            # d25c2d7611 admitted above the ordinary watermark, then
            # exhausted the next child's floor during the same run.
            free = 46_317_842_432
            target = tmp_path / "target"
            monkeypatch.setattr(
                disk_capacity,
                "_darwin_important_usage_bytes",
                lambda _: free if expired.exists() else 64 << 30,
            )
            monkeypatch.setattr(
                dx, "canonical_toolchain_root", lambda *_a, **_k: tmp_path
            )
            monkeypatch.setattr(
                disk_capacity,
                "_default_measure_free_bytes",
                lambda _: free if expired.exists() else 64 << 30,
            )
            with monkeypatch.context() as blocked:
                blocked.setattr(
                    trunk_loop, "collect_farm_targets", lambda *a, **k: None
                )
                with pytest.raises(disk_capacity.DiskCapacityError):
                    trunk_loop.require_worker_capacity(
                        host, tmp_path, tmp_path, target, env
                    )
            trunk_loop.require_worker_capacity(host, tmp_path, tmp_path, target, env)
        else:
            trunk_loop.collect_farm_targets(
                host,
                required_free_bytes=1 << 20,
                measure_free=lambda _: 0 if expired.exists() else 1 << 30,
                environ=env,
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
    """Losing a collector leaves all proof results collectable. A launched run is collected
    once without waiting ORPHANED_RUN_AGE after its launch, and left
    alone before it (2026-11-29: 39 orphaned worktrees filled the farm's disk;
    2026-11-30: an orphan held a farm worker slot for 90 minutes). A
    preparing run whose starter lease is free and that never tried a launch
    is abandoned and retired; a live starter or a tried launch keeps it."""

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
    retired: list[str] = []
    leases = {
        ("leased", trunk_loop.COLLECTOR_LEASE): trunk_loop.LeaseState.HELD,
        ("orphan", trunk_loop.COLLECTOR_LEASE): trunk_loop.LeaseState.RELEASED,
        ("attached", trunk_loop.COLLECTOR_LEASE): trunk_loop.LeaseState.RELEASED,
        ("postsubmit", trunk_loop.COLLECTOR_LEASE): trunk_loop.LeaseState.RELEASED,
        ("polled", trunk_loop.COLLECTOR_LEASE): trunk_loop.LeaseState.RELEASED,
        ("stillborn", trunk_loop.STARTER_LEASE): trunk_loop.LeaseState.RELEASED,
        ("starting", trunk_loop.STARTER_LEASE): trunk_loop.LeaseState.HELD,
        ("launching", trunk_loop.STARTER_LEASE): trunk_loop.LeaseState.RELEASED,
    }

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
    monkeypatch.setattr(
        trunk_loop,
        "lease_state",
        lambda record_path, lease=trunk_loop.COLLECTOR_LEASE: leases.get(
            (record_path.parent.name, lease), trunk_loop.LeaseState.UNOBSERVED
        ),
    )
    monkeypatch.setattr(trunk_loop, "retire_remote_run", retire)
    attached = runs / "attached" / "run.json"
    # This collector took the lease after the sweep's free-lease observation.
    with trunk_loop.collector_lease(attached):
        trunk_loop.retire_terminal_runs("farm", repo=tmp_path, now=now)

    assert collected == ["old"]
    assert (
        json.loads((runs / "orphan" / "run.json").read_text(encoding="utf-8"))["state"]
        == "launched"
    )
    assert not attached.with_name(trunk_loop.CANCEL_REQUEST).exists()
    assert sorted(retired) == ["done", "old", "stillborn"]
    stillborn = json.loads((runs / "stillborn" / "run.json").read_text("utf-8"))
    assert stillborn["state"] == "abandoned"
    for kept in ("starting", "launching"):
        record = json.loads((runs / kept / "run.json").read_text("utf-8"))
        assert record["state"] == "preparing"


def test_a_waiting_collector_survives_an_unreachable_host(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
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

    host = SimpleNamespace(name="selected-host", os=cross_run.HostOS.MACOS)
    monkeypatch.setattr(trunk_loop, "transfer_for_record", lambda record: (host, None))
    monkeypatch.setattr(trunk_loop, "observe", observe)
    monkeypatch.setattr(trunk_loop, "UNREACHABLE_POLL_S", 0)
    record = {"run_id": "r", "commit": "c", "worker": None}
    record_path = tmp_path / "run.json"
    trunk_loop.write_json(record_path, record)
    with pytest.raises(trunk_loop.ResultRefused, match="does not bind this run"):
        trunk_loop._collect_live(record_path, record, wait=True)
    assert "selected-host" in capsys.readouterr().out
    assert len(calls) == 2

    def lose_record(*_args: object, **_kwargs: object) -> tuple[None, None]:
        record_path.unlink()
        return None, None

    monkeypatch.setattr(trunk_loop, "observe", lose_record)
    with pytest.raises(
        trunk_loop.WorkerVanished, match="selected-host.*record disappeared"
    ):
        trunk_loop._collect_live(record_path, record, wait=True)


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
            trunk_loop,
            "observe_farm_service",
            lambda *_a, **_kw: (False, terminal, None),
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
        _transport: cross_run.SSHTransport,
        stage: object,
        *,
        wait_s: int,
        **_kwargs: object,
    ) -> tuple[bool, None, None]:
        assert stage == "/owned/stage"
        assert wait_s > 0
        assert trunk_loop.lease_state(record_path) is trunk_loop.LeaseState.HELD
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
        return True, None, None

    def stop(
        _host: cross_run.Host,
        _transport: cross_run.SSHTransport,
        record: dict[str, object],
        *,
        admit_already_closed: bool,
    ) -> str:
        assert admit_already_closed
        assert trunk_loop.lease_state(record_path) is trunk_loop.LeaseState.HELD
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
    assert trunk_loop.lease_state(record_path) is trunk_loop.LeaseState.RELEASED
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


@pytest.mark.parametrize(
    ("waited", "ran", "ended"),
    [
        (7200, 5399, None),
        (7200, 5401, TryPhase.RUNNING),
        (trunk_loop.WORKER_SLOT_WAIT_S + 1, 0, TryPhase.WAITING),
    ],
)
def test_a_try_spends_its_budget_only_after_the_host_admits_it(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    waited: int,
    ran: int,
    ended: TryPhase | None,
) -> None:
    """2026-12-30: a landing's queue behind a worker run spent its 5,400 s."""
    now = [0.0]
    clock = TryRunClock("landing", 5400, lambda: now[0])
    holder = "trunk-worker.0.lock (exec pid 42)"

    def phase(value: TryPhase, holder: str = "") -> PhaseObservation:
        return PhaseObservation(f"{value} {holder}", value, holder)

    # Each read of the service, and the seconds that pass after it.
    reads = [
        (None, phase(TryPhase.WAITING, holder), waited),
        (None, phase(TryPhase.ADMITTED), 0),
        (None, phase(TryPhase.RUNNING), ran),
        ({"commit": "other", "run_id": "r"}, None, 0),
    ]

    def observe(*_args: object, **_kwargs: object) -> trunk_loop.FarmObservation:
        terminal, seen, seconds = reads.pop(0)
        observation = trunk_loop.FarmObservation(terminal is None, terminal, seen)
        after[0] = seconds
        return observation

    after = [0]
    report = trunk_loop.RunLimit.report

    def reported(limit: trunk_loop.RunLimit, value: TryPhase, holder: str = "") -> None:
        report(limit, value, holder)
        now[0] += after[0]

    monkeypatch.setattr(trunk_loop, "observe_farm_service", observe)
    monkeypatch.setattr(trunk_loop.RunLimit, "report", reported)
    host = SimpleNamespace(name="farm", os=cross_run.HostOS.LINUX)
    monkeypatch.setattr(trunk_loop, "transfer_for_record", lambda _record: (host, None))
    stage = f"/owned/molt-cross-{'1' * 32}"
    record = {"run_id": "r", "commit": "c", "stage": stage, "launcher_pid": 1}
    record_path = tmp_path / "run.json"
    trunk_loop.write_json(record_path, record)
    # A run that keeps its time reaches its terminal record, which this
    # fixture makes foreign. A run past a bound is stopped before that read.
    outcome = trunk_loop.ResultRefused if ended is None else trunk_loop.RunSuperseded
    with clock.arm("candidate farm run 1") as arm, pytest.raises(outcome):
        trunk_loop._collect_live(
            record_path, record, wait=True, limit=trunk_loop.RunLimit(arm=arm)
        )
    assert clock.ended() is ended
    receipt = clock.record()
    assert receipt is not None
    assert (receipt["waited_seconds"], receipt["ran_seconds"]) == (waited, ran)
    # What a later farm run of this try may use: a wait spent none of it.
    assert clock.run_left() == max(0, 5400 - ran)
    assert receipt["waits"] == [
        {"run": "candidate farm run 1", "holder": holder, "seconds": waited}
    ]


def test_a_worker_refuses_a_service_that_ends_with_one_gate(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """The inventory says ``cgroup``. systemd's default ``OOMPolicy`` stops the
    whole service when the kernel stops one of its gates."""
    from molt.host_capacity import MemoryEnforcement
    from molt.lease_cgroup import CustodyRefusal, CustodyRefused, WorkerCgroup

    said = "DelegateControllers=memory\nOOMPolicy=stop\n"
    query = SimpleNamespace(communicate=lambda: (said, None), returncode=0)
    commands = SimpleNamespace(start_owned=lambda *_args, **_kwargs: query)
    monkeypatch.setattr(trunk_loop, "_COMMANDS", commands)
    monkeypatch.setattr(
        WorkerCgroup, "enter", lambda: pytest.fail("entered a refused service")
    )
    host = replace(
        next(
            host
            for host in cross_run.parse_inventory(cross_run.DEFAULT_INVENTORY)
            if host.name == "molt-linux"
        ),
        memory_enforcement=MemoryEnforcement.CGROUP,
    )
    stage = tmp_path / f"molt-cross-{'1' * 32}"
    with pytest.raises(CustodyRefused) as refused:
        trunk_loop.admit_memory_enforcement(host, stage)
    assert refused.value.reason is CustodyRefusal.UNIT


@pytest.mark.skipif(os.name == "nt", reason="POSIX farm host")
def test_development_work_leaves_the_last_slot_to_a_living_try(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Work that holds every slot and waits for a try's room would stop both:
    the try waits for a slot."""
    from molt import host_capacity
    from molt.file_locks import FileLockTimeout, _release_file_lock

    kernel = host_capacity.MemoryEnforcement.CGROUP
    budget = host_capacity.HostBudget(4, 4 << 30)
    monkeypatch.setattr(host_capacity.HostBudget, "observe", lambda: budget)
    monkeypatch.setattr(trunk_loop, "WORKER_SLOT_WAIT_S", 0)
    admission = trunk_loop.WorkerAdmission(
        tmp_path / "work", host_capacity.Demand(1, 1), 1, kernel
    )
    place = host_capacity.TryPlaceHold(
        admission.work_dir, 10, host_capacity.Demand(1, 1)
    )

    def slot(
        purpose: cross_run.FarmPurpose, keep_room: Callable[[], None] | None = None
    ) -> trunk_loop.WorkerSlot:
        return trunk_loop._acquire_worker_slot(
            tmp_path,
            (tmp_path / "slot-0.lock",),
            numbered=True,
            purpose=purpose,
            arrival_ns=20,
            admission=admission,
            keep_room=keep_room,
        )

    # A try with no free slot takes no room either.
    product = slot(cross_run.FarmPurpose.EXEC)
    with pytest.raises(FileLockTimeout):
        slot(cross_run.FarmPurpose.PRECHECK, place.take)
    assert not host_capacity.tries_live(admission.work_dir)
    _release_file_lock(product.lock)
    place.take()
    try:
        with pytest.raises(FileLockTimeout, match="kept for a try"):
            slot(cross_run.FarmPurpose.EXEC)
        _release_file_lock(slot(cross_run.FarmPurpose.PRECHECK).lock)
    finally:
        place.close()


def test_a_serial_base_replay_keeps_its_trys_place_on_the_farm_host(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """The base replay is a second run. A proof that queued during the
    candidate was older than it, and got the host between the two."""
    events: list[str] = []

    class Hold:
        def __init__(
            self, transport: SimpleNamespace, seconds: float, _record: dict
        ) -> None:
            assert 0 < seconds <= 5400 + trunk_loop.WORKER_SLOT_WAIT_S
            events.append(f"hold {transport.host.name}")

        def close(self) -> None:
            events.append("end")

    reads: list[TryPhase] = []

    def observe(*_args: object, **_kwargs: object) -> trunk_loop.FarmObservation:
        if not reads:
            foreign = {"commit": "other", "run_id": "r"}
            return trunk_loop.FarmObservation(False, foreign, None)
        phase = reads.pop(0)
        seen = PhaseObservation(f"{len(reads)}", phase, "")
        return trunk_loop.FarmObservation(True, None, seen)

    host = SimpleNamespace(name="farm", os=cross_run.HostOS.LINUX)
    transport = SimpleNamespace(host=host)
    monkeypatch.setattr(trunk_loop, "FarmHold", Hold)
    monkeypatch.setattr(trunk_loop, "observe_farm_service", observe)
    monkeypatch.setattr(
        trunk_loop, "transfer_for_record", lambda _record: (host, transport)
    )
    stage = f"/owned/molt-cross-{'1' * 32}"
    record = {"run_id": "r", "commit": "c", "stage": stage, "launcher_pid": 1}
    record_path = tmp_path / "run.json"
    trunk_loop.write_json(record_path, record)
    started = datetime(2026, 12, 30, tzinfo=UTC)

    def run(
        clock: TryRunClock, name: str, created: datetime, *phases: TryPhase
    ) -> datetime:
        reads[:] = phases
        with clock.arm(name) as arm, pytest.raises(trunk_loop.ResultRefused):
            limit = trunk_loop.RunLimit(arm=arm)
            arrived = limit.arrive(created)
            trunk_loop._collect_live(record_path, record, wait=True, limit=limit)
        return arrived

    waiting, admitted, running = TryPhase
    with TryPlace() as place:
        clock = TryRunClock("landing", 5400, lambda: 0.0, place=place)
        # The wait for a gate lease inside a run is no new place in the queue.
        first = run(
            clock, "candidate", started, waiting, admitted, running, waiting, running
        )
        assert events == ["hold farm"]
        # The base's own ticket keeps the order while it queues. A hold there
        # could stop a job that is ahead of it, and so both.
        base = run(clock, "base", started + timedelta(minutes=30), waiting, admitted)
        assert events == ["hold farm", "end", "hold farm"]
    assert events == ["hold farm", "end", "hold farm", "end"]
    assert first == base == started


def test_the_queue_of_one_arm_hides_no_run_of_another() -> None:
    now = [0.0]
    clock = TryRunClock("landing", 100, lambda: now[0])
    candidate, base = clock.arm("candidate"), clock.arm("base")
    now[0] = 30
    candidate.report(TryPhase.RUNNING)
    now[0] = 129
    assert clock.ended() is None
    now[0] = 130
    assert clock.ended() is TryPhase.RUNNING
    # The base's later phase cannot clear a bound already reached.
    with candidate, base:
        pass
    assert clock.ended() is TryPhase.RUNNING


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

    class Transport(cross_run.SSHTransport):
        def shell_command(self, script: str, *, timeout: int = 60) -> str:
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
    transport = Transport(host)
    transport.execution_dir = str(stage)
    record = {"stage": str(stage), "nonce": nonce}
    description.write_text("active", encoding="ascii")
    phases = PhaseRecord(stage / PHASE_RECORD)
    unreported = trunk_loop.observe_farm_service(transport, str(stage), wait_s=0)
    assert unreported == (True, None, None)
    # A changed phase ends the host-side wait at once; the last one does not.
    phases.report(TryPhase.WAITING, "trunk-worker.lock (exec pid 42)")
    queued = trunk_loop.observe_farm_service(transport, str(stage), wait_s=50)
    assert queued.phase is not None and queued.phase.phase is TryPhase.WAITING
    assert queued.phase.holder == "trunk-worker.lock (exec pid 42)"
    phases.report(TryPhase.RUNNING, "")
    running = trunk_loop.observe_farm_service(
        transport, str(stage), wait_s=50, known=queued.phase
    )
    assert running.phase is not None and running.phase.phase is TryPhase.RUNNING
    assert running == trunk_loop.observe_farm_service(
        transport, str(stage), wait_s=0, known=running.phase
    )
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
    assert trunk_loop.lease_state(record) is trunk_loop.LeaseState.UNOBSERVED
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
        assert trunk_loop.lease_state(record) is trunk_loop.LeaseState.HELD
        with pytest.raises(RuntimeError, match="another process holds"):
            with trunk_loop.collector_lease(record):
                pass
        from concurrent.futures import ThreadPoolExecutor

        from molt.file_locks import wait_for_writer_exit

        with ThreadPoolExecutor(max_workers=1) as pool:
            release = pool.submit(
                wait_for_writer_exit, tmp_path / trunk_loop.COLLECTOR_LEASE
            )
            try:
                assert not release.done()
            finally:
                close_owned_test_process(holder)
            release.result()
        assert trunk_loop.lease_state(record) is trunk_loop.LeaseState.RELEASED
        with trunk_loop.collector_lease(record):
            pass
    finally:
        close_owned_test_process(holder)


def test_a_stalled_collector_round_ends_the_process_and_frees_its_lease(
    tmp_path: Path,
) -> None:
    """A round stuck below Python cannot be interrupted, and its lease made
    `cancel` a request nobody read (HF-1456). The process ends with every
    stack on stderr although a second collector thread keeps starting rounds."""
    record = tmp_path / "run.json"
    record.write_text("{}", encoding="utf-8")
    root = Path(trunk_loop.__file__).resolve().parents[1]
    child = (
        "import sys, threading, time; sys.path.insert(0, sys.argv[1]); "
        "from pathlib import Path; from tools import trunk_loop\n"
        "def live():\n"
        "    with trunk_loop.round_deadline(120.0) as start_round:\n"
        "        while True:\n"
        "            start_round(); time.sleep(0.05)\n"
        "threading.Thread(target=live, daemon=True).start()\n"
        "with trunk_loop.collector_lease(Path(sys.argv[2])):\n"
        "    with trunk_loop.round_deadline(1.0):\n"
        "        time.sleep(300)\n"
    )
    holder = start_owned_test_process(
        [sys.executable, "-c", child, str(root), str(record)],
        stderr=subprocess.PIPE,
        text=True,
        encoding="utf-8",
    )
    try:
        _, stderr = holder.communicate(timeout=60)
        assert holder.returncode == 1
        assert "a collector round outlasted its limit" in stderr
        assert stderr.count("Thread ") >= 3
        assert trunk_loop.lease_state(record) is trunk_loop.LeaseState.RELEASED
    finally:
        close_owned_test_process(holder)


def test_farm_request_launch_uses_the_inventory_it_routed_with(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from tomllib import TOMLDecodeError

    from tools import trunk_landing
    from tools.cross_run import ExecutionIdentity, FarmPurpose, HostOS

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
    (tmp_path / ".python-version").write_text("3.12.16\n", encoding="utf-8")
    assert trunk_landing.farm_platform(tmp_path, FarmPurpose.LANDING) == (
        ExecutionIdentity(HostOS.LINUX, "x86_64", "3.12"),
    )
    host = "farm"
    inventory.write_text("inventory changed during the run", encoding="utf-8")
    pinned = trunk_landing._pinned_hosts(inventory)
    assert trunk_loop.selected_host(
        pinned, host, ["landing"], landing=True
    ).checkout == ("/proof/molt-src")

    with pytest.raises(TOMLDecodeError):
        trunk_landing.farm_platform(tmp_path, FarmPurpose.LANDING)

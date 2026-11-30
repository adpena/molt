from __future__ import annotations

import zipfile
from pathlib import Path

import pytest

from tools import trunk_loop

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


class _Probe:
    def __init__(self, answer: str) -> None:
        self.answer, self.scripts = answer, []

    def shell_command(self, script: str, *, timeout: int = 60) -> str:
        self.scripts.append(script)
        return self.answer


def test_host_busy_reads_the_worker_lock_with_the_maintenance_probe() -> None:
    host = type("Host", (), {"remote_dir": "/home/u/Molt/tmp/trunk-loop"})()
    for answer, busy in (("busy", True), ("idle", False)):
        probe = _Probe(answer)
        assert trunk_loop.host_busy(host, probe) is busy
        assert "/home/u/Molt/tmp/trunk-loop/trunk-worker.lock" in probe.scripts[0]
        assert 'flock -n "$lock" true' in probe.scripts[0]
        # Every worker slot's lock, not only the first slot's.
        assert "/home/u/Molt/tmp/trunk-loop/trunk-worker.*.lock" in probe.scripts[0]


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
    reports the host busy instead of refusing at once."""
    from molt.file_locks import FileLockTimeout, _release_file_lock
    from tools import trunk_loop

    first = trunk_loop._acquire_worker_slot(tmp_path, 2)
    second = trunk_loop._acquire_worker_slot(tmp_path, 2)

    def name(slot: trunk_loop.WorkerSlot) -> str:
        return Path(slot.lock.registry_key).name

    assert {name(first), name(second)} == {
        "trunk-worker.lock",
        "trunk-worker.1.lock",
    }
    # Concurrent slots never share a Cargo target: one worktree's crates
    # would overwrite the other's between a build and its link.
    targets = {
        trunk_loop.slot_cargo_target(tmp_path, slot.index) for slot in (first, second)
    }
    assert targets == {
        tmp_path / "cache" / "cargo-workspace",
        tmp_path / "cache" / "cargo-workspace.1",
    }
    monkeypatch.setattr(trunk_loop, "WORKER_SLOT_WAIT_S", 0)
    try:
        trunk_loop._acquire_worker_slot(tmp_path, 2)
    except FileLockTimeout as exc:
        assert "2 trunk worker slot(s)" in str(exc)
    else:
        raise AssertionError("a third run took a slot two runs hold")
    _release_file_lock(first.lock)
    third = trunk_loop._acquire_worker_slot(tmp_path, 2)
    assert name(third) == name(first)
    assert third.index == first.index
    _release_file_lock(second.lock)
    _release_file_lock(third.lock)


def test_wsl_capacity_credits_the_images_own_slack(tmp_path: Path) -> None:
    """A guest build's room on the Windows drive is the drive's free space plus
    the bytes the dynamic image already holds that ext4 does not use: freed
    blocks are reused inside the image (2026-11-29: C: alone refused every
    run while the image held 23 GB of slack). Other paths measure as usual."""
    import os
    from molt.disk_capacity import _default_measure_free_bytes
    from tools import trunk_loop

    drive = tmp_path / "c"
    image = drive / "Molt" / "wsl" / "guest" / "ext4.vhdx"
    image.parent.mkdir(parents=True)
    stats = os.statvfs(tmp_path)
    used = (stats.f_blocks - stats.f_bfree) * stats.f_frsize
    slack = 10 << 30
    with image.open("wb") as handle:
        handle.truncate(used + slack)  # sparse: the length is the allocation
    measure = trunk_loop.wsl_host_room(
        r"C:\Molt\wsl\guest\ext4.vhdx", guest_root=tmp_path, mount_root=tmp_path
    )
    credited = measure(drive) - _default_measure_free_bytes(drive)
    assert abs(credited - slack) < (1 << 30)
    assert measure(tmp_path) == _default_measure_free_bytes(tmp_path)


def test_the_retirement_sweep_resolves_runs_that_lost_their_collector(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """A run still recorded as launched long after its start lost its
    collector; the sweep collects it once without waiting, so its terminal
    state retires its farm worktrees. A young launched run belongs to a live
    collector and is left alone (2026-11-29: 39 orphaned worktrees filled the
    farm's disk)."""
    import json
    from datetime import UTC, datetime, timedelta

    from molt import dx
    from tools import trunk_loop

    now = datetime(2026, 11, 30, tzinfo=UTC)
    runs = tmp_path / "evidence" / "trunk-loop" / "c0ffee" / "farm" / "runs"
    states = {
        "old": ("launched", now - timedelta(hours=13)),
        "young": ("launched", now - timedelta(hours=1)),
        "done": ("collected", now - timedelta(hours=30)),
    }
    for run_id, (state, created) in states.items():
        (runs / run_id).mkdir(parents=True)
        (runs / run_id / "run.json").write_text(
            json.dumps(
                {
                    "schema": trunk_loop.SCHEMA,
                    "run_id": run_id,
                    "state": state,
                    "created_at": created.isoformat(),
                }
            ),
            encoding="utf-8",
        )
    collected: list[str] = []
    retired: list[str] = []

    def collect(record_path: Path, *, wait: bool) -> int:
        assert wait is False
        record = json.loads(record_path.read_text(encoding="utf-8"))
        collected.append(record["run_id"])
        record["state"] = "vanished"
        record_path.write_text(json.dumps(record), encoding="utf-8")
        raise trunk_loop.WorkerVanished("gone")

    def retire(record_path: Path, record: dict) -> str:
        retired.append(record["run_id"])
        return "retired"

    monkeypatch.setattr(dx, "artifact_root", lambda repo: tmp_path)
    monkeypatch.setattr(trunk_loop, "collect", collect)
    monkeypatch.setattr(trunk_loop, "retire_remote_run", retire)
    trunk_loop.retire_terminal_runs("farm", repo=tmp_path, now=now)

    assert collected == ["old"]
    assert sorted(retired) == ["done", "old"]

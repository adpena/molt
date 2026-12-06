"""Post-custody callback and allocation telemetry contract tests."""

from __future__ import annotations

from collections.abc import Mapping
import os
from pathlib import Path
import sys
import time

import pytest

from tools import memory_guard
from tests.process_guard_common import HUNG_CHILD_SOURCE


def _run(command: list[str], *, on_spawn=None):
    # Default orphan cleanup: on POSIX it is the scratch-closure authority, so
    # disabling it makes every successful child an infrastructure failure.
    # A Windows Job supersedes it inside the guard.
    return memory_guard.run_guarded(
        command,
        max_rss_kb=512 * 1024,
        max_total_rss_kb=768 * 1024,
        poll_interval=0.02,
        capture_output=True,
        on_spawn=on_spawn,
    )


def _run_observed_memory_tree(
    monkeypatch, tmp_path, *, sampler=memory_guard.sample_processes
):
    release = tmp_path / "observed"
    ready = [tmp_path / name for name in ("child", "grandchild")]
    spawned = []
    observations = []
    pending = None
    real_total = memory_guard.total_rss
    real_record = memory_guard._record_sample

    def account_tree(samples, *, root_pid, **kwargs):
        nonlocal pending
        total = real_total(samples, root_pid=root_pid, **kwargs)
        pending = None
        if spawned != [root_pid] or not all(path.exists() for path in ready):
            return total
        members = {int(path.read_text(encoding="utf-8")) for path in ready}
        watched = kwargs["watched"]
        if members <= watched and all(samples[pid].rss_kb > 0 for pid in members):
            sizes = [samples[pid].rss_kb for pid in watched]
            pending = (total, sum(sizes), max(sizes))
        return total

    def record_then_release(**kwargs):
        real_record(**kwargs)
        if pending is not None and kwargs["total"] is pending[0]:
            total, expected_total, expected_peak = pending
            peak = kwargs["peak"]
            if total is not None and peak is not None and kwargs["violation"] is None:
                observations.append(
                    (expected_total, expected_peak, total.rss_kb, peak.rss_kb)
                )
                release.touch()

    # Observe the real accounting and recording boundaries. In particular,
    # Darwin's birth-checked lazy RSS must bind before either subject exits.
    monkeypatch.setattr(memory_guard, "total_rss", account_tree)
    monkeypatch.setattr(memory_guard, "_record_sample", record_then_release)
    script = (
        "import os,pathlib,subprocess,sys,time\n"
        "root = pathlib.Path(sys.argv[1])\n"
        "allocation = bytearray(20_000_000)\n"
        "ready = root / sys.argv[2]\n"
        "staged = ready.with_suffix('.tmp')\n"
        "staged.write_text(str(os.getpid()), encoding='utf-8')\n"
        "staged.replace(ready)\n"
        "child = None\n"
        "if sys.argv[2] == 'child':\n"
        "    child = subprocess.Popen([sys.executable, '-c', sys.argv[3], "
        "str(root), 'grandchild'])\n"
        "while not (root / 'observed').exists():\n"
        "    time.sleep(0.01)\n"
        "if child is not None:\n"
        "    assert child.wait() == 0\n"
    )
    result = memory_guard.run_guarded(
        [sys.executable, "-c", script, str(tmp_path), "child", script],
        max_rss_kb=256 * 1024,
        max_total_rss_kb=512 * 1024,
        poll_interval=0.01,
        timeout=30.0,
        sampler=sampler,
        capture_output=True,
        on_spawn=spawned.append,
        samples_jsonl=str(tmp_path / "samples.jsonl"),
    )
    assert result.returncode == 0, result.stderr
    assert result.descendants_closed
    assert observations, "the guard never accounted both live allocations"
    for expected_total, expected_peak, total, peak in observations:
        assert total == expected_total
        assert peak == expected_peak
        assert total > peak
    assert result.peak_total is not None
    assert result.peak_total.rss_kb >= max(row[0] for row in observations)
    return result


def test_on_spawn_observes_custodied_child() -> None:
    spawned: list[int] = []

    result = _run(
        [sys.executable, "-c", "print('ok')"],
        on_spawn=spawned.append,
    )

    assert result.returncode == 0
    assert len(spawned) == 1
    assert result.child_process is not None
    assert spawned == [result.child_process.pid]
    if sys.platform.startswith("win"):
        assert result.peak_job_commit_bytes is not None
        assert result.peak_job_commit_bytes > 0
    else:
        assert result.peak_job_commit_bytes is None


def test_on_spawn_failure_reaps_the_owned_child_tree() -> None:
    spawned: list[int] = []

    def fail_after_custody(pid: int) -> None:
        spawned.append(pid)
        raise RuntimeError("forced callback failure")

    with pytest.raises(RuntimeError, match="forced callback failure"):
        _run(
            [sys.executable, "-c", HUNG_CHILD_SOURCE],
            on_spawn=fail_after_custody,
        )

    assert len(spawned) == 1
    for _ in range(100):
        if spawned[0] not in memory_guard.sample_processes():
            break
        time.sleep(0.01)
    assert spawned[0] not in memory_guard.sample_processes()


@pytest.mark.skipif(
    not sys.platform.startswith("win"),
    reason="exact Job Object completion is Windows-only",
)
def test_run_guarded_does_not_return_with_live_job_descendants(tmp_path) -> None:
    pidfile = tmp_path / "grandchild.pid"
    child = (
        "import pathlib,subprocess,sys;"
        f"gc=subprocess.Popen([sys.executable,'-c',{HUNG_CHILD_SOURCE!r}]);"
        "pathlib.Path(sys.argv[1]).write_text(str(gc.pid),encoding='utf-8')"
    )

    result = _run([sys.executable, "-c", child, str(pidfile)])

    assert result.returncode == 0
    assert pidfile.read_text(encoding="utf-8").strip()
    assert result.windows_job_cleanup is not None
    assert result.windows_job_cleanup.completed
    assert result.windows_job_cleanup.terminated_remaining_processes
    assert result.windows_job_cleanup.before.active_processes >= 1
    assert result.windows_job_cleanup.after.active_processes == 0


@pytest.mark.skipif(not sys.platform.startswith("win"), reason="Windows Job telemetry")
def test_windows_job_sampling_automatically_avoids_global_process_table(
    monkeypatch, tmp_path
) -> None:
    global_samples = 0

    def forbidden_global_sampler():
        nonlocal global_samples
        global_samples += 1
        raise AssertionError("owned-tree measurement must not scan the whole host")

    result = _run_observed_memory_tree(
        monkeypatch, tmp_path, sampler=forbidden_global_sampler
    )

    assert result.returncode == 0
    assert global_samples == 0
    assert result.peak_total is not None
    assert result.peak_total.rss_kb > 4_000
    assert result.peak_job_commit_bytes is not None
    assert result.peak_job_commit_bytes > 0
    assert result.sampling_telemetry is not None
    assert result.sampling_telemetry.source == "windows_job_members"
    assert result.sampling_telemetry.process_rows > 0
    assert result.sampling_telemetry.max_process_rows < 16
    assert result.sampling_telemetry.observer_wall_time_s > 0.0
    duty_cycle = result.sampling_telemetry.observer_cpu_duty_cycle
    if result.sampling_telemetry.observer_cpu_time_s > 0.0:
        assert duty_cycle is not None and 0.0 < duty_cycle <= 1.0
    else:
        # A coarse Windows CPU clock can read zero; the share is unmeasurable.
        assert duty_cycle is None


@pytest.mark.skipif(
    not memory_guard._process_model.posix_custody_reads_partial_rows(),
    reason="this host reads the process table for custody",
)
@pytest.mark.parametrize(
    "sample_delay_s", [0.0, 0.5], ids=["host-speed", "throttled-sampler"]
)
def test_guard_polls_read_the_tree_not_the_host_table(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, sample_delay_s: float
) -> None:
    # Each poll once read every process of the host (about 1,300 kern.proc rows
    # on a developer Mac, or every /proc entry) to keep the few of this tree.
    if sample_delay_s:
        real_custody = memory_guard.sample_processes_custody

        def slow_custody(*args, **kwargs):
            time.sleep(sample_delay_s)  # A host that samples slowly.
            return real_custody(*args, **kwargs)

        monkeypatch.setattr(memory_guard, "sample_processes_custody", slow_custody)

    result = _run_observed_memory_tree(monkeypatch, tmp_path)

    assert result.returncode == 0
    assert result.sampling_telemetry is not None
    assert (
        result.sampling_telemetry.source
        == memory_guard._process_model.posix_custody_source()
    )
    # The tree's rows plus the guard's own lineage, never the host table.
    lineage = memory_guard._process_model.posix_custody_lineage(os.getpid())
    assert 2 <= result.sampling_telemetry.max_process_rows <= len(lineage) + 4
    assert result.peak_total is not None and result.peak is not None
    # Same-sample strict aggregation is checked above. Exit rusage may carry
    # a larger earlier process peak, distinct from the sampled tree's peak.


@pytest.mark.skipif(
    not memory_guard._process_model.posix_custody_reads_partial_rows(),
    reason="this host reads the process table for custody",
)
def test_guard_kill_decides_protection_on_the_host_table(monkeypatch) -> None:
    # Without a reserved root group, polls read custody rows and a kill reads
    # the host table before it judges which groups it may signal.
    kills: list[tuple[str, object]] = []
    original = memory_guard.terminate_watched_processes

    def recording(root_pid, **kwargs):  # noqa: ANN001, ANN003, ANN202
        kills.append((kwargs["reason"], kwargs.get("samples")))
        return original(root_pid, **kwargs)

    monkeypatch.setattr(memory_guard, "terminate_watched_processes", recording)
    monkeypatch.setattr(memory_guard, "owned_root_group_signal", lambda *a, **k: None)

    result = memory_guard.run_guarded(
        [
            sys.executable,
            "-c",
            "x=bytearray(200_000_000)\n" + HUNG_CHILD_SOURCE,
        ],
        max_rss_kb=64 * 1024,
        poll_interval=0.01,
        capture_output=True,
    )

    assert result.returncode != 0
    assert result.sampling_telemetry is not None
    assert (
        result.sampling_telemetry.source
        == memory_guard._process_model.posix_custody_source()
    )
    decision = [samples for reason, samples in kills if reason == "rss_limit"]
    assert decision and isinstance(decision[0], Mapping)
    # Wider than any poll's custody rows: the host table, not the tree.
    assert len(decision[0]) > result.sampling_telemetry.max_process_rows


@pytest.mark.skipif(os.name != "posix", reason="POSIX process-group custody")
def test_memory_kill_signals_the_reserved_root_group(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    # The unreaped root reserves its group: the kill signals that group and
    # judges no sampled member, so it reads no host table first.
    kills: list[str] = []
    original = memory_guard.terminate_watched_processes

    def recording(root_pid, **kwargs):  # noqa: ANN001, ANN003, ANN202
        kills.append(kwargs["reason"])
        return original(root_pid, **kwargs)

    monkeypatch.setattr(memory_guard, "terminate_watched_processes", recording)
    result = memory_guard.run_guarded(
        [sys.executable, "-c", "x=bytearray(200_000_000)\n" + HUNG_CHILD_SOURCE],
        max_rss_kb=64 * 1024,
        poll_interval=0.01,
        capture_output=True,
    )

    assert result.returncode != 0
    assert result.descendants_closed
    assert "rss_limit" not in kills
    group_signals = [
        action
        for report in result.termination_reports
        if report.reason == "rss_limit"
        for action in report.actions
        if action.target_kind == "process_group" and action.signal_name == "SIGTERM"
    ]
    assert [action.result for action in group_signals] == ["sent"]


@pytest.mark.skipif(not sys.platform.startswith("win"), reason="Windows Job telemetry")
def test_windows_job_sampling_preserves_process_and_tree_rss_semantics(
    monkeypatch, tmp_path
) -> None:
    result = _run_observed_memory_tree(monkeypatch, tmp_path)

    assert result.returncode == 0
    assert result.peak is not None
    assert result.peak_total is not None
    assert result.peak.scope == "process"
    assert result.peak_total.scope == "process_tree"
    assert result.sampling_telemetry is not None
    assert result.sampling_telemetry.max_process_rows >= 2


@pytest.mark.skipif(not sys.platform.startswith("win"), reason="Windows Job telemetry")
def test_windows_job_sampling_tolerates_proven_member_exit_churn() -> None:
    churn = (
        "import subprocess,sys;"
        "[subprocess.run([sys.executable,'-c','pass'],check=True) for _ in range(40)]"
    )

    result = memory_guard.run_guarded(
        [sys.executable, "-c", churn],
        max_rss_kb=256 * 1024,
        max_total_rss_kb=512 * 1024,
        poll_interval=0.002,
        capture_output=True,
    )

    assert result.returncode == 0
    assert result.violation is None
    assert result.sampling_telemetry is not None
    assert result.sampling_telemetry.source == "windows_job_members"
    assert result.sampling_telemetry.enforcement_complete


def test_owner_cancellation_uses_guard_custody_and_proves_child_closure(tmp_path):
    cancellation = tmp_path / "cancel"
    result = memory_guard.run_guarded(
        [sys.executable, "-c", HUNG_CHILD_SOURCE],
        max_rss_kb=512 * 1024,
        max_total_rss_kb=768 * 1024,
        poll_interval=0.02,
        capture_output=True,
        on_spawn=lambda _pid: cancellation.touch(),
        cancellation_requested=cancellation.exists,
    )
    assert result.cancelled
    assert result.guard_signal is None
    assert not result.timed_out
    assert result.descendants_closed
    assert result.child_returncode is not None
    assert memory_guard._incident_payload(result)["reason"] == "owner_cancellation"
    if result.windows_job_cleanup is not None:
        # The Job is the exact owner on Windows; no duplicate per-PID
        # termination reports are manufactured for a successful Job cleanup.
        assert result.windows_job_cleanup.completed
        assert result.windows_job_cleanup.after.active_processes == 0
    else:
        assert any(
            report.reason == "owner_cancellation"
            for report in result.termination_reports
        )
    assert result.child_process.pid not in memory_guard.sample_processes()


@pytest.mark.skipif(os.name != "posix", reason="POSIX process-group custody")
def test_termination_closes_group_members_born_after_the_last_sample() -> None:
    """A member forked after the guard's last sample has no recorded birth.

    Termination must still reach it and prove closure: the unreaped root
    reserves its process group. Matching members against the last sample
    skipped the SIGKILL and left closure indeterminate (0f335109f post-submit,
    an owner cancellation). The root traps SIGTERM and forks inside the trap,
    so the member is born after the guard's pre-signal sample and lives through
    the timeout's 0.25 s grace. A shell root has no Python stack dump.
    """
    token = f"{30 + (os.getpid() % 1000) / 1000 + time.monotonic_ns() % 997 / 1e6:.6f}"
    result = memory_guard.run_guarded(
        ["sh", "-c", f"trap 'sleep {token} &' TERM; while :; do sleep 0.05; done"],
        max_rss_kb=512 * 1024,
        max_total_rss_kb=768 * 1024,
        poll_interval=0.05,
        timeout=0.5,
        capture_output=True,
    )
    assert result.timed_out
    assert result.descendants_closed
    assert result.infrastructure_failure is None
    assert not [
        sample
        for sample in memory_guard.sample_processes().values()
        if token in sample.command
    ]

"""The host capacity authority counts the CPUs and memory a process may use."""

from __future__ import annotations

import errno
import functools
import json
import os
import sys
import time
from contextlib import AbstractContextManager
from dataclasses import replace
from pathlib import Path
from typing import BinaryIO

import pytest

from molt import host_capacity, lease_cgroup
from tests.process_guard_common import (
    check_output_guarded_test_process,
    install_module_view,
    run_guarded_test_process,
)


def _unified(tmp_path: Path, quotas: dict[str, str]) -> tuple[Path, Path]:
    root = tmp_path / "cgroup"
    for relative, quota in quotas.items():
        directory = root / relative
        directory.mkdir(parents=True, exist_ok=True)
        (directory / "cpu.max").write_text(quota + "\n", encoding="utf-8")
    membership = tmp_path / "membership"
    membership.write_text("0::/build/compiler\n", encoding="utf-8")
    return root, membership


@pytest.mark.parametrize(
    "quotas, expected",
    [
        ({"build/compiler": "250000 100000"}, 2.5),
        ({"build/compiler": "max 100000"}, None),
        # A quota on an ancestor bounds every cgroup beneath it.
        ({"build/compiler": "max 100000", "build": "100000 100000"}, 1.0),
        ({"build/compiler": "400000 100000", "build": "300000 100000"}, 3.0),
        ({"build/compiler": "100000 0"}, None),
    ],
    ids=["own", "unlimited", "ancestor", "tightest", "zero-period"],
)
def test_unified_cgroup_quota(tmp_path: Path, quotas, expected) -> None:
    root, membership = _unified(tmp_path, quotas)
    assert (
        host_capacity.cgroup_cpu_quota(cgroup_root=root, membership_path=membership)
        == expected
    )


@pytest.mark.parametrize(
    "quota, expected", [("150000", 1.5), ("-1", None)], ids=["quota", "unlimited"]
)
def test_legacy_cgroup_quota(tmp_path: Path, quota: str, expected) -> None:
    root = tmp_path / "cgroup"
    directory = root / "cpu,cpuacct" / "build"
    directory.mkdir(parents=True)
    (directory / "cpu.cfs_quota_us").write_text(quota, encoding="utf-8")
    (directory / "cpu.cfs_period_us").write_text("100000", encoding="utf-8")
    membership = tmp_path / "membership"
    membership.write_text("4:cpu,cpuacct:/build\n2:memory:/build\n", encoding="utf-8")
    assert (
        host_capacity.cgroup_cpu_quota(cgroup_root=root, membership_path=membership)
        == expected
    )


def test_no_cgroup_membership_is_no_quota(tmp_path: Path) -> None:
    assert (
        host_capacity.cgroup_cpu_quota(
            cgroup_root=tmp_path, membership_path=tmp_path / "absent"
        )
        is None
    )


def _linux_views(monkeypatch, affinity: set[int]):
    """A Python 3.12 Linux process, seen only by the module under test."""
    install_module_view(monkeypatch, "sys", sys, host_capacity, platform="linux")
    os_view = install_module_view(
        monkeypatch, "os", os, host_capacity, sched_getaffinity=lambda pid: affinity
    )
    monkeypatch.delattr(os_view, "process_cpu_count", raising=False)
    return os_view


def test_cpu_count_takes_the_quota_below_the_cpus(tmp_path: Path, monkeypatch) -> None:
    root, membership = _unified(tmp_path, {"build/compiler": "250000 100000"})
    os_view = _linux_views(monkeypatch, set(range(16)))
    assert host_capacity.cpu_count(cgroup_root=root, membership_path=membership) == 2
    # Affinity bounds the count when the quota is larger.
    monkeypatch.setattr(os_view, "sched_getaffinity", lambda pid: {0})
    assert host_capacity.cpu_count(cgroup_root=root, membership_path=membership) == 1


def test_cpu_count_is_at_least_one_under_a_fractional_quota(
    tmp_path: Path, monkeypatch
) -> None:
    root, membership = _unified(tmp_path, {"build/compiler": "50000 100000"})
    _linux_views(monkeypatch, set(range(16)))
    assert host_capacity.cpu_count(cgroup_root=root, membership_path=membership) == 1


def test_shared_worker_policy_caps_cpu_by_total_and_live_memory(monkeypatch) -> None:
    gib = 1024**3
    monkeypatch.delenv(host_capacity.MEMORY_SLICE_ENV, raising=False)
    monkeypatch.setattr(
        host_capacity, "_probe_memory_bytes", lambda: (64 * gib, 5 * gib)
    )

    assert (
        host_capacity.worker_count(
            bytes_per_worker=gib,
            headroom_bytes=2 * gib,
            cpus=32,
        )
        == 3
    )


def test_linux_worker_memory_respects_cgroup_capacity(tmp_path: Path) -> None:
    gib = 1024**3
    meminfo = tmp_path / "meminfo"
    cgroup = tmp_path / "cgroup"
    membership = tmp_path / "cgroup.membership"
    active_cgroup = cgroup / "tenant" / "compiler"
    active_cgroup.mkdir(parents=True)
    membership.write_text("0::/tenant/compiler\n", encoding="utf-8")
    meminfo.write_text(
        "MemTotal:       67108864 kB\nMemAvailable:   50331648 kB\n",
        encoding="utf-8",
    )
    (active_cgroup / "memory.max").write_text(str(8 * gib), encoding="utf-8")
    (active_cgroup / "memory.current").write_text(str(3 * gib), encoding="utf-8")
    (active_cgroup / "memory.stat").write_text(
        f"anon {2 * gib}\ninactive_file {gib}\n",
        encoding="utf-8",
    )

    assert host_capacity.linux_memory_bytes(
        meminfo_path=meminfo,
        cgroup_root=cgroup,
        cgroup_membership_path=membership,
    ) == (8 * gib, 6 * gib)


def test_linux_worker_memory_supports_legacy_cgroup_membership(tmp_path: Path) -> None:
    gib = 1024**3
    meminfo = tmp_path / "meminfo"
    membership = tmp_path / "cgroup.membership"
    cgroup = tmp_path / "cgroup"
    active_cgroup = cgroup / "memory" / "legacy" / "compiler"
    active_cgroup.mkdir(parents=True)
    membership.write_text("5:cpu,memory:/legacy/compiler\n", encoding="utf-8")
    meminfo.write_text(
        "MemTotal:       67108864 kB\nMemAvailable:   50331648 kB\n",
        encoding="utf-8",
    )
    (active_cgroup / "memory.limit_in_bytes").write_text(
        str(12 * gib), encoding="utf-8"
    )
    (active_cgroup / "memory.usage_in_bytes").write_text(str(4 * gib), encoding="utf-8")
    (active_cgroup / "memory.stat").write_text(
        f"total_inactive_file {2 * gib}\n",
        encoding="utf-8",
    )

    assert host_capacity.linux_memory_bytes(
        meminfo_path=meminfo,
        cgroup_root=cgroup,
        cgroup_membership_path=membership,
    ) == (12 * gib, 10 * gib)


def test_linux_worker_memory_treats_zero_cgroup_usage_as_exact(tmp_path: Path) -> None:
    gib = 1024**3
    meminfo = tmp_path / "meminfo"
    membership = tmp_path / "cgroup.membership"
    active_cgroup = tmp_path / "cgroup" / "compiler"
    active_cgroup.mkdir(parents=True)
    membership.write_text("0::/compiler\n", encoding="utf-8")
    meminfo.write_text(
        "MemTotal:       67108864 kB\nMemAvailable:   50331648 kB\n",
        encoding="utf-8",
    )
    (active_cgroup / "memory.max").write_text(str(8 * gib), encoding="utf-8")
    (active_cgroup / "memory.current").write_text("0", encoding="utf-8")
    (active_cgroup / "memory.stat").write_text("inactive_file 0\n", encoding="utf-8")

    assert host_capacity.linux_memory_bytes(
        meminfo_path=meminfo,
        cgroup_root=tmp_path / "cgroup",
        cgroup_membership_path=membership,
    ) == (8 * gib, 8 * gib)


def test_darwin_available_bytes_counts_free_inactive_speculative_purgeable() -> None:
    pages = {
        "Pages free": 10,
        "Pages active": 99,
        "Pages inactive": 20,
        "Pages speculative": 3,
        "Pages purgeable": 2,
        "Pages wired down": 88,
        "Pages occupied by compressor": 7,
    }

    assert host_capacity.darwin_available_bytes(16_384, pages) == (
        (10 + 20 + 3 + 2) * 16_384
    )
    assert host_capacity.darwin_available_bytes(16_384, {"Pages active": 9}) is None


@pytest.mark.skipif(sys.platform != "darwin", reason="Darwin Mach VM statistics")
def test_actual_darwin_vm_pages_match_vm_stat() -> None:
    """vm_stat formats the same Mach counters through its own code path."""

    def vm_stat() -> tuple[str, dict[str, int]]:
        text = str(
            check_output_guarded_test_process(
                ["vm_stat"], env={**os.environ, "LC_ALL": "C"}, timeout=30.0
            )
        )
        reported: dict[str, int] = {}
        for line in text.splitlines()[1:]:
            name, _, value = line.partition(":")
            if value.strip().rstrip(".").isdigit():
                reported[name.strip().strip('"')] = int(value.strip().rstrip("."))
        return text.splitlines()[0], reported

    repo_root = Path(__file__).resolve().parents[1]

    def fresh_read() -> tuple[int, dict[str, int]]:
        # macOS rate-limits host_statistics64 for non-platform binaries and
        # answers a process's excess calls in one window with cached counters:
        # in CI this process read "Pages free" as 41,711 in three rounds while
        # vm_stat moved from 55,942 to 54,811. vm_stat is a platform binary and
        # exempt, and a new process's first call is never rate-limited.
        text = check_output_guarded_test_process(
            [
                sys.executable,
                "-c",
                "import json, molt.host_capacity as m; "
                "print(json.dumps(m.darwin_vm_pages()))",
            ],
            cwd=repo_root,
            env={**os.environ, "PYTHONPATH": str(repo_root / "src")},
            timeout=60.0,
        )
        page_size, pages = json.loads(str(text))
        return int(page_size), {str(k): int(v) for k, v in pages.items()}

    # Counters move while a busy host runs other tests, so bracket each read
    # between two vm_stat samples. Pages move between buckets in bursts, so
    # the slack is 1% of all pages; a wrong counter mapping is a fixed offset
    # that escapes every bracket.
    header, sample = vm_stat()
    rounds = []
    for _ in range(3):
        page_size, pages = fresh_read()
        _header, after = vm_stat()
        rounds.append((sample, pages, after))
        sample = after
    assert f"page size of {page_size} bytes" in header
    buckets = (
        "Pages free",
        "Pages active",
        "Pages inactive",
        "Pages speculative",
        "Pages throttled",
        "Pages wired down",
        "Pages occupied by compressor",
    )
    slack = max(1024, sum(rounds[0][0][name] for name in buckets) // 100)

    def bracketed(name: str, before: dict, count: int, after: dict) -> bool:
        low, high = sorted((before[name], after[name]))
        return low - slack <= count <= high + slack

    for name in rounds[0][1]:
        assert any(
            bracketed(name, before, pages[name], after)
            for before, pages, after in rounds
        ), (name, slack, [(b[name], p[name], a[name]) for b, p, a in rounds])


@pytest.mark.skipif(sys.platform != "darwin", reason="Darwin Mach VM statistics")
def test_darwin_memory_bytes_reports_live_available_memory(monkeypatch) -> None:
    """Available memory is vm_stat's free, inactive, speculative and purgeable
    pages, never the total alone (dx once read a sysctl macOS lacks)."""
    # The machine's memory, not the slice the enclosing guard exports.
    monkeypatch.delenv(host_capacity.MEMORY_SLICE_ENV, raising=False)
    text = str(
        check_output_guarded_test_process(
            ["vm_stat"], env={**os.environ, "LC_ALL": "C"}, timeout=30.0
        )
    )
    lines = text.splitlines()
    page_size = int(lines[0].split("page size of ")[1].split()[0])
    rows = {}
    for line in lines[1:]:
        name, _, value = line.partition(":")
        if value.strip().rstrip(".").isdigit():
            rows[name.strip().strip('"')] = int(value.strip().rstrip("."))
    expected = page_size * sum(
        rows[name] for name in host_capacity.DARWIN_AVAILABLE_PAGE_ROWS
    )
    total, available = host_capacity.memory_capacity().bounded_bytes
    assert total is not None and available is not None
    # Pages move between samples on a busy host; a wrong source is far off.
    assert abs(available - expected) <= total // 50, (available, expected, total)


def test_a_parent_memory_slice_keeps_raw_and_bounded_readings(monkeypatch) -> None:
    gib = 1024**3
    monkeypatch.setattr(
        host_capacity, "_probe_memory_bytes", lambda: (64 * gib, 40 * gib)
    )
    monkeypatch.setenv(host_capacity.MEMORY_SLICE_ENV, str(8 * gib))
    capacity = host_capacity.memory_capacity()
    assert capacity.total_bytes == 64 * gib
    assert capacity.available_bytes == 40 * gib
    assert capacity.tree_limit_bytes == 8 * gib
    assert capacity.bounded_bytes == (8 * gib, 8 * gib)
    monkeypatch.setenv(host_capacity.MEMORY_SLICE_ENV, str(128 * gib))
    assert host_capacity.memory_capacity().bounded_bytes == (64 * gib, 40 * gib)
    # Five compilers that each took the whole slice could pass the grant. The
    # jobs size the workers and leave the kill limit alone.
    monkeypatch.setenv(host_capacity.SHARED_JOBS_ENV, "4")
    monkeypatch.setattr(host_capacity, "cpu_count", lambda: 18)
    shared = host_capacity.memory_capacity()
    assert shared.job_bytes == (16 * gib, 10 * gib)
    assert shared.bounded_bytes == (64 * gib, 40 * gib)
    assert shared.tree_limit_bytes == 128 * gib
    assert host_capacity.job_cpu_count() == 4
    monkeypatch.setenv(host_capacity.MEMORY_SLICE_ENV, "eight")
    with pytest.raises(ValueError, match="must be a positive integer"):
        host_capacity.memory_capacity().bounded_bytes


def test_a_slice_already_holds_the_machine_reserve(monkeypatch) -> None:
    gib = 1024**3
    monkeypatch.setattr(
        host_capacity, "_probe_memory_bytes", lambda: (64 * gib, 40 * gib)
    )
    monkeypatch.delenv(host_capacity.MEMORY_SLICE_ENV, raising=False)
    capacity = host_capacity.memory_capacity()
    assert host_capacity.headroom_bytes(capacity) == host_capacity.reserve_bytes(
        64 * gib
    )
    # A parent cut the slice from memory beyond the reserve.
    monkeypatch.setenv(host_capacity.MEMORY_SLICE_ENV, str(3 * gib))
    delegated = host_capacity.memory_capacity()
    assert host_capacity.headroom_bytes(delegated) == 0
    assert delegated.bounded_bytes == (3 * gib, 3 * gib)
    # Headroom belongs to this captured allocation, not a later environment
    # or a second native observation of a different host state.
    monkeypatch.setenv(host_capacity.MEMORY_SLICE_ENV, "later-invalid-selection")
    monkeypatch.setattr(
        host_capacity,
        "_probe_memory_bytes",
        lambda: pytest.fail("headroom must not observe memory a second time"),
    )
    assert host_capacity.headroom_bytes(capacity) == host_capacity.reserve_bytes(
        64 * gib
    )
    assert host_capacity.headroom_bytes(delegated) == 0


@pytest.mark.parametrize(
    "levels,allowed,expected",
    [
        # Through M4: performance cores, then efficiency cores.
        ((("Performance", 6), ("Efficiency", 4)), 18, 6),
        # M5 Max: Super and Performance cores and no efficiency cores
        # (2026-11-13: reading level 0 alone gave this host 6 of 18 CPUs).
        ((("Super", 6), ("Performance", 12)), 18, 18),
        ((("Super", 6), ("Performance", 12)), 2, 2),
        # Unreadable levels keep the affinity-bounded count.
        ((("Performance", None), ("Efficiency", 4)), 8, 8),
        (None, 8, 8),
    ],
)
def test_executor_cpu_budget_leaves_only_efficiency_cores_within_affinity(
    monkeypatch: pytest.MonkeyPatch,
    levels: tuple[tuple[str, int | None], ...] | None,
    allowed: int,
    expected: int,
) -> None:
    install_module_view(monkeypatch, "sys", sys, host_capacity, platform="darwin")
    monkeypatch.setattr(host_capacity, "cpu_count", lambda: allowed)
    integers: dict[str, int] = {} if levels is None else {"hw.nperflevels": len(levels)}
    strings: dict[str, str] = {}
    for index, (name, physical) in enumerate(levels or ()):
        strings[f"hw.perflevel{index}.name"] = name
        if physical is not None:
            integers[f"hw.perflevel{index}.physicalcpu"] = physical
    monkeypatch.setattr(host_capacity, "_darwin_sysctl_integer", integers.get)
    monkeypatch.setattr(host_capacity, "_darwin_sysctl_string", strings.get)
    assert host_capacity.execution_cpu_count() == expected


def test_executor_cpu_budget_reads_level_zero_without_a_level_count(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    install_module_view(monkeypatch, "sys", sys, host_capacity, platform="darwin")
    monkeypatch.setattr(host_capacity, "cpu_count", lambda: 18)
    monkeypatch.setattr(
        host_capacity,
        "_darwin_sysctl_integer",
        {"hw.perflevel0.physicalcpu": 6}.get,
    )
    assert host_capacity.execution_cpu_count() == 6


@pytest.mark.skipif(sys.platform != "darwin", reason="reads this Mac's sysctls")
def test_darwin_sysctl_readers_read_this_host() -> None:
    assert host_capacity._darwin_sysctl_integer("hw.nperflevels") >= 1
    assert host_capacity._darwin_sysctl_string("hw.perflevel0.name")
    assert host_capacity._darwin_sysctl_integer("hw.memsize") > 0


# --------------------------------------------------------------------------
# Host work admission (HF-623)
# --------------------------------------------------------------------------


@pytest.fixture
def fast_poll(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(host_capacity, "_POLL_SECONDS", 0.01)


def _held_elsewhere(state_dir: Path, name: str) -> BinaryIO:
    """An exclusive lock taken through a separate open, as another job's is."""
    state_dir.mkdir(parents=True, exist_ok=True)
    handle = open(state_dir / name, "a+b")  # noqa: SIM115
    assert host_capacity._try_exclusive(handle)
    (state_dir / name).with_suffix(".holder").write_text(
        "landing try run (abc123)\n", encoding="utf-8"
    )
    return handle


@pytest.mark.skipif(os.name == "nt", reason="flock semantics per open description")
def test_a_heavy_job_waits_for_the_holder_and_names_it(
    tmp_path: Path, fast_poll: None
) -> None:
    import threading

    state = tmp_path / "host-work"
    holder = _held_elsewhere(state, "development.lock")
    said: list[str] = []
    admitted = threading.Event()

    def job() -> None:
        with host_capacity.host_work_slot(
            state,
            label="consumer gate",
            work=host_capacity.HostWorkClass.DEVELOPMENT,
            say=said.append,
        ):
            admitted.set()

    worker = threading.Thread(target=job)
    worker.start()
    assert not admitted.wait(0.2)  # the slot is taken: the job waits
    host_capacity._release(state / "development.lock", holder)
    worker.join(5)
    assert admitted.is_set()
    assert said and "waits for landing try run (abc123)" in said[0]


@pytest.mark.skipif(os.name == "nt", reason="flock semantics per open description")
def test_landings_and_development_checks_never_wait_for_each_other(
    tmp_path: Path, fast_poll: None
) -> None:
    # 2026-11-13: a lane's 96-file consumer gate held the one shared slot and
    # stopped every landing for 19 minutes. Integration and development work
    # now hold separate slots.
    state = tmp_path / "host-work"
    landing = _held_elsewhere(state, "landing.lock")
    integration = _held_elsewhere(state, "heavy.lock")
    with host_capacity.host_work_slot(
        state,
        label="consumer gate",
        work=host_capacity.HostWorkClass.DEVELOPMENT,
        say=lambda _: None,
    ) as admission:
        assert admission.waited_seconds < 1
    host_capacity._release(state / "heavy.lock", integration)
    host_capacity._release(state / "landing.lock", landing)
    development = _held_elsewhere(state, "development.lock")
    with host_capacity.host_work_slot(
        state,
        label="landing batch",
        work=host_capacity.HostWorkClass.INTEGRATION,
        say=lambda _: None,
    ) as admission:
        assert admission.waited_seconds < 1
    host_capacity._release(state / "development.lock", development)


@pytest.mark.skipif(os.name == "nt", reason="flock semantics per open description")
def test_work_the_holder_starts_is_admitted_inside_the_holders_slot(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # A landing holds the slot and its tests run a consumer gate in a child
    # process. The child opens the lock files itself, so without the inherited
    # mark it would wait for its own ancestor until the landing's budget ended.
    monkeypatch.delenv(host_capacity.HOST_WORK_HELD_ENV, raising=False)
    state = tmp_path / "host-work"
    child = (
        "import sys, time\n"
        "from pathlib import Path\n"
        "from molt import host_capacity\n"
        "with host_capacity.host_work_slot(Path(sys.argv[1]), label='gate',"
        " work=host_capacity.HostWorkClass.DEVELOPMENT, say=print,"
        " clock=time.monotonic) as a:\n"
        "    print(f'admitted {a.waited_seconds}')\n"
    )
    with host_capacity.host_work_slot(
        state,
        label="landing batch",
        work=host_capacity.HostWorkClass.INTEGRATION,
        say=lambda _: None,
    ):
        mark = host_capacity.held_slot_environment()
        assert mark == {host_capacity.HOST_WORK_HELD_ENV: str(state.resolve())}
        # A nested request in the holder's own process is admitted at once.
        with host_capacity.host_work_slot(
            state,
            label="nested gate",
            work=host_capacity.HostWorkClass.DEVELOPMENT,
            say=lambda _: None,
        ) as inner:
            assert inner.waited_seconds == 0.0
        nested = run_guarded_test_process(
            [sys.executable, "-c", child, str(state)],
            check=True,
            timeout=30,
            env={**os.environ, **mark},
        )
    assert nested.stdout.strip() == "admitted 0.0"
    # The mark ends with the holder's body, and the process environment is
    # never written (CLI custody).
    assert host_capacity.held_slot_environment() == {}
    assert host_capacity.HOST_WORK_HELD_ENV not in os.environ


def test_a_landing_is_admitted_at_once_and_releases_both_locks(tmp_path: Path) -> None:
    state = tmp_path / "host-work"
    with pytest.raises(RuntimeError, match="gate failed"):
        with host_capacity.host_work_slot(
            state,
            label="landing batch",
            work=host_capacity.HostWorkClass.INTEGRATION,
            say=lambda _: None,
        ) as admission:
            assert admission.waited_seconds < 1
            assert (
                (state / "heavy.holder")
                .read_text(encoding="utf-8")
                .startswith("landing batch")
            )
            raise RuntimeError("gate failed")
    # Both locks are free again and no stale holder record remains.
    for name in ("heavy.lock", "landing.lock"):
        handle = open(state / name, "a+b")  # noqa: SIM115
        assert host_capacity._try_exclusive(handle)
        host_capacity._release(state / name, handle)
    assert not (state / "heavy.holder").exists()
    assert not (state / "landing.holder").exists()


_QUEUED_CHILD = (
    "import sys, time\n"
    "from pathlib import Path\n"
    "from molt import host_capacity\n"
    "host_capacity._POLL_SECONDS = 0.02\n"
    "state, name, log = Path(sys.argv[1]), sys.argv[2], Path(sys.argv[3])\n"
    "with host_capacity.host_work_slot(state, label=name,"
    " work=host_capacity.HostWorkClass.DEVELOPMENT, say=lambda _: None):\n"
    "    with log.open('a', encoding='utf-8') as out:\n"
    "        out.write(name + '\\n')\n"
)


def _queued_tickets(state: Path) -> list[Path]:
    return sorted((state / "development.queue").glob("*.ticket"))


@pytest.mark.skipif(os.name == "nt", reason="flock semantics per open description")
def test_waiters_are_admitted_in_arrival_order(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """2026-11-14: a try run that had waited 21 minutes longer lost the slot
    to a newer one, because a polling flock admits whoever polls first."""
    from tests.process_guard_common import (
        close_owned_test_process,
        start_owned_test_process,
    )

    monkeypatch.delenv(host_capacity.HOST_WORK_HELD_ENV, raising=False)
    state = tmp_path / "host-work"
    log = tmp_path / "admitted.txt"
    holder = _held_elsewhere(state, "development.lock")
    children = []
    try:
        for name in ("first", "second", "third", "fourth", "fifth"):
            children.append(
                start_owned_test_process(
                    [sys.executable, "-c", _QUEUED_CHILD, str(state), name, str(log)]
                )
            )
            # Each child joins the queue before the next one starts.
            deadline = time.monotonic() + 300
            while len(_queued_tickets(state)) < len(children):
                assert children[-1].poll() is None and time.monotonic() < deadline
                time.sleep(0.02)
    finally:
        host_capacity._release(state / "development.lock", holder)
        for child in children:
            assert child.wait(timeout=300) == 0
            close_owned_test_process(child)
    assert log.read_text(encoding="utf-8").split() == [
        "first",
        "second",
        "third",
        "fourth",
        "fifth",
    ]
    assert _queued_tickets(state) == []


def test_an_abandoned_ticket_never_blocks_the_queue(tmp_path: Path) -> None:
    """A waiter that died left its ticket; nobody holds its lock, so the
    next waiter removes it instead of waiting behind it."""
    state = tmp_path / "host-work"
    queue = state / "development.queue"
    queue.mkdir(parents=True)
    abandoned = queue / f"{0:020d}-1-deadbeef.ticket"
    abandoned.write_bytes(b"")
    with host_capacity.host_work_slot(
        state,
        label="consumer gate",
        work=host_capacity.HostWorkClass.DEVELOPMENT,
        say=lambda _: None,
    ) as admission:
        assert admission.waited_seconds < 1
    assert not abandoned.exists()


@pytest.mark.skipif(os.name == "nt", reason="Windows publishes no ticket by rename")
def test_a_part_that_cannot_queue_leaves_no_ticket_behind(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """The next part's own ticket met a full disk. The reserved ticket stayed at
    the head of the queue for a job that had stopped."""
    work = host_capacity.HostWorkClass.TRY_RUN
    place = host_capacity.QueuePlace()

    def full_disk(*_paths: object) -> None:
        raise OSError(errno.ENOSPC, "no space left on device")

    host_capacity._drop_ticket(*place.take(tmp_path, work, _demand(1)))
    place.reserve(_demand(2))
    (reserved,) = tmp_path.iterdir()
    with monkeypatch.context() as patch:
        patch.setattr(host_capacity.os, "replace", full_disk)
        # The reserved ticket states the next part's demand, so it serves it.
        ticket = place.take(tmp_path, work, _demand(2))
        assert ticket[0] == reserved
        host_capacity._drop_ticket(*ticket)
    place.reserve(None)
    with monkeypatch.context() as patch:
        patch.setattr(host_capacity.os, "replace", full_disk)
        with pytest.raises(OSError):
            place.take(tmp_path, work, _demand(3))
    assert not list(tmp_path.iterdir())


def test_a_try_run_queues_ahead_of_earlier_development_work(tmp_path: Path) -> None:
    """2026-12-07: a landing's try run waited 568 s behind postsubmit."""
    queue = tmp_path / "development.queue"
    development = host_capacity.HostWorkClass.DEVELOPMENT.queue_rank
    earlier, earlier_handle = host_capacity._take_ticket(queue, development)
    try_run, try_handle = host_capacity._take_ticket(
        queue, host_capacity.HostWorkClass.TRY_RUN.queue_rank
    )
    try:
        assert host_capacity._first_in_line(queue, try_run)
        assert not host_capacity._first_in_line(queue, earlier)
        # An unending stream of new try runs cannot pass a waiting postsubmit.
        postsubmit, post_handle = host_capacity._take_ticket(
            queue,
            host_capacity.HostWorkClass.POSTSUBMIT.queue_rank,
            arrival_ns=time.time_ns() - 61_000_000_000,
        )
        try:
            assert host_capacity._first_in_line(queue, postsubmit)
            assert not host_capacity._first_in_line(queue, try_run)
        finally:
            host_capacity._drop_ticket(postsubmit, post_handle)
    finally:
        host_capacity._drop_ticket(try_run, try_handle)
        host_capacity._drop_ticket(earlier, earlier_handle)


def test_a_dead_holders_record_never_names_it_as_the_holder(tmp_path: Path) -> None:
    """2026-12-07: a killed consumer gate's record outlived its lock."""
    lock = tmp_path / "development.lock"
    lock.touch()
    record = lock.with_suffix(".holder")
    record.write_text("consumer gate (pid 79524)\n", encoding="utf-8")
    assert "pid 79524" not in host_capacity._holder(lock)
    assert not record.exists()
    handle = host_capacity._acquire(
        lock, "live gate", lambda _: None, time.monotonic, 1
    )
    try:
        assert host_capacity._holder(lock).startswith("live gate")
    finally:
        host_capacity._release(lock, handle)


_GIB_BYTES = 1024**3
_BUDGET = host_capacity.HostBudget(cpus=18, memory_bytes=100 * _GIB_BYTES)


def _demand(workers: int, gib: float = 2.5) -> host_capacity.Demand:
    return host_capacity.Demand(workers, int(gib * _GIB_BYTES))


def _share(lease: object) -> tuple[int, int]:
    assert isinstance(lease, host_capacity.Lease)
    return lease.cpus, lease.memory_bytes


def test_elastic_host_work_uses_the_available_fraction() -> None:
    budget = host_capacity.HostBudget(cpus=6, memory_bytes=12 * _GIB_BYTES)
    held = [host_capacity.Lease(2, 6 * _GIB_BYTES, None)]
    flexible = host_capacity.Demand(5, 2 * _GIB_BYTES, minimum_cpus=1)

    assert _share(host_capacity.admit(budget, flexible, held)) == (3, 6 * _GIB_BYTES)
    work = host_capacity.HostWorkClass
    unknown = host_capacity.Lease.from_grant(
        {"workers": 1, "memory_bytes": 1, "label": "unknown"}
    )
    assert isinstance(
        host_capacity.admit(budget, flexible, [unknown], work=work.TRY_RUN),
        host_capacity.Refusal,
    )
    for product in (work.DEVELOPMENT, work.MEASUREMENT):
        for first, second in ((product, work.TRY_RUN), (work.TRY_RUN, product)):
            lease = host_capacity.admit(budget, flexible, (), work=first)
            assert isinstance(lease, host_capacity.Lease)
            assert _share(
                host_capacity.admit(budget, flexible, [lease], work=first)
            ) == (1, 2 * _GIB_BYTES)
            assert isinstance(
                host_capacity.admit(budget, flexible, [lease], work=second),
                host_capacity.Refusal,
            )
    fixed = host_capacity.Demand(5, 2 * _GIB_BYTES)
    assert isinstance(host_capacity.admit(budget, fixed, held), host_capacity.Refusal)
    crowded = [host_capacity.Lease(1, 11 * _GIB_BYTES, None)]
    assert isinstance(
        host_capacity.admit(budget, flexible, crowded), host_capacity.Refusal
    )
    # Already committed memory and presently available memory constrain the
    # new share independently. The live sample already reflects resident work.
    limited = host_capacity.HostBudget(
        cpus=6, memory_bytes=12 * _GIB_BYTES, available_bytes=4 * _GIB_BYTES
    )
    assert _share(host_capacity.admit(limited, flexible, held)) == (2, 4 * _GIB_BYTES)


_KERNEL = replace(_BUDGET, enforcement=host_capacity.MemoryEnforcement.CGROUP)


def test_kernel_held_grants_never_sum_past_the_budget() -> None:
    """Each job's limit was all free memory, so two jobs could commit it twice."""
    work = host_capacity.HostWorkClass
    first = host_capacity.admit(_KERNEL, _demand(9), (), work=work.TRY_RUN)
    assert isinstance(first, host_capacity.Lease)
    # Half the CPUs hold half the memory, above the declared share.
    assert first.limit_bytes == 50 * _GIB_BYTES
    held = replace(first, cgroup="/lease-1")
    second = host_capacity.admit(_KERNEL, _demand(9), (held,))
    assert isinstance(second, host_capacity.Lease)
    assert second.limit_bytes == 50 * _GIB_BYTES
    both = (held, replace(second, cgroup="/lease-2"))
    assert _KERNEL.free_memory(both) == 0
    # The live sample still counts the unused part of a grant as free.
    live = replace(_KERNEL, available_bytes=70 * _GIB_BYTES)
    assert live.free_memory((held,)) == 20 * _GIB_BYTES
    # A share above its part of the CPUs is the grant. The rest is too small.
    wide = host_capacity.admit(_KERNEL, _demand(9, 9), ())
    assert isinstance(wide, host_capacity.Lease)
    assert wide.limit_bytes == 81 * _GIB_BYTES
    wide = replace(wide, cgroup="/lease-3")
    for peer in (wide, host_capacity.Lease(1, _GIB_BYTES, None, "older controller")):
        assert isinstance(
            host_capacity.admit(_KERNEL, _demand(1, 20), (peer,)),
            host_capacity.Refusal,
        )


def test_a_try_beside_development_work_gets_all_it_asked_for_or_waits() -> None:
    """A try took the CPUs that development work left, and ran a whole batch at
    that size on its own time."""
    work = host_capacity.HostWorkClass
    kernel = host_capacity.HostBudget(
        12, 72 * _GIB_BYTES, enforcement=host_capacity.MemoryEnforcement.CGROUP
    )
    elastic = host_capacity.Demand(6, _GIB_BYTES, minimum_cpus=1)

    def held(cpus: int, by: host_capacity.HostWorkClass) -> host_capacity.Lease:
        limit = cpus * 6 * _GIB_BYTES
        return host_capacity.Lease(cpus, _GIB_BYTES, limit, "peer", by, "/lease")

    tried = functools.partial(host_capacity.admit, kernel, elastic, work=work.TRY_RUN)
    beside = tried([held(6, work.DEVELOPMENT)])
    assert _share(beside) == (6, 6 * _GIB_BYTES)
    assert isinstance(tried([held(7, work.DEVELOPMENT)]), host_capacity.Refusal)
    # A grant above its part of the CPUs squeezes the try's memory alone.
    wide = replace(held(1, work.DEVELOPMENT), limit_bytes=40 * _GIB_BYTES)
    assert isinstance(tried([wide]), host_capacity.Refusal)
    # Memory that no lease owns is not development work's: two halves fit.
    live = replace(kernel, available_bytes=70 * _GIB_BYTES)
    half = host_capacity.admit(
        live, elastic, [held(6, work.DEVELOPMENT)], work=work.TRY_RUN
    )
    assert isinstance(half, host_capacity.Lease)
    assert (half.cpus, half.limit_bytes) == (6, 34 * _GIB_BYTES)
    # Another try left less than it asked for: it takes that.
    assert _share(tried([held(7, work.TRY_RUN)])) == (5, 5 * _GIB_BYTES)
    # Its waiting ticket keeps the same room, not its smallest size.
    claim = host_capacity.Demand.from_record(elastic.record())
    late = host_capacity.admit(
        kernel, elastic, [held(4, work.DEVELOPMENT)], reserved=[claim]
    )
    assert _share(late) == (2, 2 * _GIB_BYTES)


@pytest.mark.skipif(os.name == "nt", reason="flock semantics per open description")
def test_development_work_enters_beside_a_try_only_if_a_waiting_try_still_fits(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """A try and development work never shared a host, whatever its size."""
    from molt.host_capacity import HostWorkClass, TryPlaceHold

    monkeypatch.setattr(host_capacity.HostBudget, "observe", lambda: _BUDGET)
    lock = tmp_path / "development.lock"
    running = host_capacity.Lease(
        9, 50 * _GIB_BYTES, 50 * _GIB_BYTES, "try", HostWorkClass.TRY_RUN
    )
    running = replace(running, cgroup=str(tmp_path / "lease"), arrival_ns=10)

    def refusal() -> str | None:
        with host_capacity.development_window(
            tmp_path, HostWorkClass.DEVELOPMENT, _demand(1, 20), _KERNEL.enforcement
        ) as verdict:
            return verdict

    queue = lock.with_suffix(".queue")
    grant = host_capacity._publish_grant(lock, running)
    place = TryPlaceHold(tmp_path, 10, _demand(1, 90))
    tickets = []
    try:
        # The live try's own place keeps nothing beside its lease.
        place.take()
        assert refusal() is None
        waits = host_capacity._claim(HostWorkClass.TRY_RUN, _demand(9, 5))
        tickets.append(host_capacity._take_ticket(queue, 0, claim=waits))
        assert "1 waiting tries" in (refusal() or "")
        # The two arms of a try have one arrival time.
        for _arm in range(2):
            tickets.append(
                host_capacity._take_ticket(queue, 0, arrival_ns=20, claim=waits)
            )
        assert "3 waiting tries" in (refusal() or "")
        for _arm in range(2):
            host_capacity._drop_ticket(*tickets.pop())
        # The try passes older work that leaves it that room, or both wait.
        older = host_capacity._claim(HostWorkClass.DEVELOPMENT, _demand(1))
        tickets.append(host_capacity._take_ticket(queue, 0, arrival_ns=1, claim=older))
        passes = host_capacity.try_passes(_KERNEL.enforcement, HostWorkClass.TRY_RUN)
        assert host_capacity.preceding_ticket(queue, tickets[0][0]) == tickets[1][0]
        assert host_capacity.preceding_ticket(queue, tickets[0][0], passes) is None
    finally:
        place.close()
        for held in (*tickets, grant):
            host_capacity._drop_ticket(*held)


@pytest.fixture
def cgroupfs(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    """A cgroup v2 tree in a directory: ``mkdir`` makes the kernel's files and
    ``rmdir`` removes them."""
    files = {
        "cgroup.procs": "",
        "cgroup.events": "populated 0\n",
        "memory.events": "oom 0\noom_kill 0\n",
        "memory.peak": "0\n",
    }
    root = tmp_path / "service"
    make, remove = Path.mkdir, Path.rmdir

    def mkdir(
        path: Path, mode: int = 0o777, parents: bool = False, exist_ok: bool = False
    ) -> None:
        make(path, mode, parents, exist_ok)
        if root in path.parents:
            for name, text in files.items():
                (path / name).write_text(text, encoding="ascii")

    def rmdir(path: Path) -> None:
        for entry in path.iterdir():
            entry.unlink()  # a cgroup that still has a child refuses
        remove(path)

    make(root)
    monkeypatch.setattr(Path, "mkdir", mkdir)
    monkeypatch.setattr(Path, "rmdir", rmdir)
    return root


def _held_slot(
    tmp_path: Path, service: Path
) -> AbstractContextManager[host_capacity.HostWorkAdmission]:
    return host_capacity.host_work_slot(
        tmp_path / "work",
        label="held",
        work=host_capacity.HostWorkClass.DEVELOPMENT,
        say=lambda _line: None,
        demand=_demand(9),
        observe_budget=lambda: _BUDGET,
        custody=lease_cgroup.WorkerCgroup(service),
    )


def test_a_service_with_no_memory_controller_is_refused(
    cgroupfs: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Its leases would have had no limit."""
    (cgroupfs / "cgroup.procs").write_text("7\n", encoding="ascii")
    monkeypatch.setattr(lease_cgroup, "own_cgroup", lambda: cgroupfs)

    def refuse(_path: Path) -> None:
        raise OSError(errno.ENOENT, "memory is not in cgroup.controllers")

    monkeypatch.setattr(lease_cgroup, "_delegate_memory", refuse)
    with pytest.raises(lease_cgroup.CustodyRefused) as refused:
        lease_cgroup.WorkerCgroup.enter()
    assert refused.value.reason is lease_cgroup.CustodyRefusal.UNDELEGATED


@pytest.mark.skipif(os.name == "nt", reason="cgroups are Linux; flock is POSIX")
def test_a_grant_never_outlives_or_precedes_its_cgroup(
    tmp_path: Path, cgroupfs: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Admission counts a grant while its file is there. A grant with no limit
    behind it, or one dropped while its processes live, commits memory twice."""
    grants = host_capacity.development_grants(tmp_path / "work")

    def refuse(_path: Path) -> None:
        raise OSError(errno.EBUSY, "the kernel refused the write")

    with monkeypatch.context() as broken:
        broken.setattr(lease_cgroup, "_delegate_memory", refuse)
        with pytest.raises(OSError, match="refused the write"):
            with _held_slot(tmp_path, cgroupfs):
                raise AssertionError("admitted without a limit")
    assert not list(cgroupfs.iterdir())
    assert not list(grants.glob("*"))
    assert not list(grants.with_suffix(".queue").glob("*"))

    close, closed = lease_cgroup.LeaseCgroup.close, []

    def observed(lease: lease_cgroup.LeaseCgroup) -> None:
        close(lease)
        closed.append((lease.path.exists(), len(list(grants.glob("*.grant")))))

    monkeypatch.setattr(lease_cgroup.LeaseCgroup, "close", observed)
    with _held_slot(tmp_path, cgroupfs) as admission:
        lease, cgroup = admission.lease, admission.cgroup
        assert lease is not None and cgroup is not None
        assert (cgroup.path / "memory.max").read_text(encoding="ascii") == str(
            lease.limit_bytes
        )
        assert (cgroup.path / "memory.swap.max").read_text(encoding="ascii") == "0"
        cgroup.gate()
    assert closed == [(False, 1)]
    assert not list(grants.glob("*"))


def test_only_a_lease_that_reached_its_grant_names_a_memory_stop(
    cgroupfs: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """The kernel counts ``oom_kill`` for a host that runs out as well. And a
    receipt writer that shares its command's gate dies with it."""
    lease = lease_cgroup.WorkerCgroup(cgroupfs).lease("1", 4 * _GIB_BYTES)
    writer = lease.writer()
    monkeypatch.setattr(lease_cgroup, "own_cgroup", lambda: writer.path)
    gate = lease_cgroup.command_gate()
    assert gate is not None and gate.path.parent == lease.path != gate.path
    assert not (writer.path / "memory.oom.group").exists()
    assert lease_cgroup.held_grant(writer.path) == 4 * _GIB_BYTES
    (gate.path / "memory.events").write_text("oom 0\noom_kill 1\n", encoding="ascii")
    (gate.path / "memory.peak").write_text("9\n", encoding="ascii")
    assert gate.memory_stop() is None
    (lease.path / "memory.events").write_text("oom 1\noom_kill 1\n", encoding="ascii")
    assert gate.memory_stop() == 9
    assert writer.memory_stop() is None
    # Only a receipt writer's guard makes a gate.
    monkeypatch.setattr(lease_cgroup, "own_cgroup", lambda: gate.path)
    assert lease_cgroup.command_gate() is None


def test_live_memory_cannot_grant_even_one_worker_when_its_bytes_do_not_fit() -> None:
    budget = host_capacity.HostBudget(8, 16 * _GIB_BYTES, _GIB_BYTES)
    demand = host_capacity.Demand(8, 2 * _GIB_BYTES, minimum_cpus=1)

    refusal = host_capacity.admit(budget, demand, ())
    assert isinstance(refusal, host_capacity.Refusal)
    assert refusal.free_memory_bytes == _GIB_BYTES


def test_fixed_development_share_waits_for_all_its_workers() -> None:
    demand = host_capacity.Demand(4, 2 * _GIB_BYTES)

    budget = host_capacity.HostBudget(8, 16 * _GIB_BYTES, 7 * _GIB_BYTES)
    assert isinstance(host_capacity.admit(budget, demand, ()), host_capacity.Refusal)

    budget = host_capacity.HostBudget(8, 16 * _GIB_BYTES, 8 * _GIB_BYTES)
    assert _share(host_capacity.admit(budget, demand, ())) == (4, 8 * _GIB_BYTES)


def test_a_compiler_tree_memory_floor_does_not_cap_pytest_cpus() -> None:
    gib = _GIB_BYTES
    demand = host_capacity.Demand(24, gib, minimum_cpus=1, memory_floor_bytes=8 * gib)
    budget = host_capacity.HostBudget(24, 24 * gib, 16 * gib)
    assert _share(host_capacity.admit(budget, demand, ())) == (16, 16 * gib)
    held = host_capacity.Lease(22, 16 * gib, 16 * gib)
    assert _share(host_capacity.admit(budget, demand, (held,))) == (2, 8 * gib)
    held = host_capacity.Lease(4, 17 * gib, 17 * gib)
    assert isinstance(
        host_capacity.admit(budget, demand, (held,)), host_capacity.Refusal
    )


def test_a_demand_for_the_whole_class_starts_at_its_declared_floor() -> None:
    """HF-1455: an idle host never shows its whole budget free, so such a
    demand waited without end. It still waits for every peer, and no job starts
    below its declared floor, however small one CPU's part of it is."""
    gib = _GIB_BYTES
    demand = host_capacity.Demand(
        12,
        24 * gib // 12,
        minimum_cpus=1,
        memory_floor_bytes=24 * gib,
        declared_floor_bytes=8 * gib,
    )
    idle = host_capacity.HostBudget(12, 24 * gib, 22 * gib)
    assert _share(host_capacity.admit(idle, demand, ())) == (11, 22 * gib)
    exact = replace(idle, available_bytes=8 * gib)
    assert _share(host_capacity.admit(exact, demand, ())) == (4, 8 * gib)
    low = replace(idle, available_bytes=8 * gib - 1)
    peer = host_capacity.Lease(1, gib, gib)
    undeclared = replace(demand, declared_floor_bytes=0)
    for observed, asked, held in (
        (idle, demand, (peer,)),
        (low, demand, ()),
        (idle, undeclared, ()),
    ):
        assert isinstance(
            host_capacity.admit(observed, asked, held), host_capacity.Refusal
        )


def test_impossible_live_memory_admission_refuses_before_waiting() -> None:
    budget = host_capacity.HostBudget(8, 4 * _GIB_BYTES, 3 * _GIB_BYTES)
    demand = host_capacity.Demand(1, 5 * _GIB_BYTES)

    with pytest.raises(ValueError, match="cannot ever admit"):
        host_capacity.admit(budget, demand, ())


@pytest.mark.parametrize("postsubmit", [False, True])
def test_development_grant_waits_for_live_memory_and_publishes_the_actual_share(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, fast_poll: None, postsubmit: bool
) -> None:
    from tools.molt_dev_gates import _postsubmit_budget

    samples = iter((8 * _GIB_BYTES, 36 * _GIB_BYTES))
    monkeypatch.setattr(host_capacity, "cpu_count", lambda: 18)
    monkeypatch.setattr(
        host_capacity,
        "memory_capacity",
        lambda: host_capacity.MemoryCapacity(128 * _GIB_BYTES, next(samples)),
    )
    state = tmp_path / "host-work"
    waiting: list[str] = []
    with host_capacity.host_work_slot(
        state,
        label="wide consumer gate",
        observe_budget=_postsubmit_budget if postsubmit else None,
        work=host_capacity.HostWorkClass.DEVELOPMENT,
        say=waiting.append,
        demand=host_capacity.Demand(936, 4 * _GIB_BYTES, minimum_cpus=2),
    ) as admission:
        # 36 GiB live less 7.68 GiB reserve leaves room for seven workers.
        assert _share(admission.lease) == (7, 28 * _GIB_BYTES)
        # The kill limit is the memory free at admission, not the share: a
        # share as the limit stopped a gate one worker over its unit with the
        # host's memory free (HF-1116, collision 1).
        assert admission.lease is not None
        assert admission.lease.limit_bytes == 36 * _GIB_BYTES - (
            host_capacity.reserve_bytes(128 * _GIB_BYTES)
        )
        assert waiting and "waits" in waiting[0]
        assert [
            _share(lease)
            for lease in host_capacity._live_grants(state / "development.lock")
        ] == [(7, 28 * _GIB_BYTES)]


@pytest.mark.skipif(os.name == "nt", reason="flock semantics per open description")
def test_two_moderate_gates_share_the_host_and_a_large_one_waits(
    tmp_path: Path, fast_poll: None
) -> None:
    # 2026-11-15: a 13-file gate held the one development slot for 69
    # minutes; larger gates waited 30-36 minutes. Gates now hold shares.
    import threading

    state = tmp_path / "host-work"
    state.mkdir()
    lock = state / "development.lock"
    nine = (9, int(9 * 2.5 * _GIB_BYTES))
    other = host_capacity._publish_grant(
        lock, host_capacity.Lease(*nine, None, "consumer gate (slot-17, 9 test files)")
    )
    beside: list[str] = []
    with host_capacity.host_work_slot(
        state,
        label="consumer gate (slot-19, 9 test files)",
        work=host_capacity.HostWorkClass.DEVELOPMENT,
        say=beside.append,
        demand=_demand(9),
        observe_budget=lambda: _BUDGET,
    ) as admission:
        assert beside == []  # admitted beside the other gate, never waiting
        assert _share(admission.lease) == nine
    # The same capacity would admit an elastic request. The published
    # development lease must still keep a landing try run out.
    grants = host_capacity._live_grants(lock)
    assert isinstance(
        host_capacity.admit(
            _BUDGET, _demand(1), grants, work=host_capacity.HostWorkClass.TRY_RUN
        ),
        host_capacity.Refusal,
    )
    # A development run can use the available half even when it preferred more.
    with host_capacity.host_work_slot(
        state,
        label="elastic landing try run",
        work=host_capacity.HostWorkClass.DEVELOPMENT,
        say=beside.append,
        demand=host_capacity.Demand(12, int(2.5 * _GIB_BYTES), minimum_cpus=1),
        observe_budget=lambda: _BUDGET,
    ) as admission:
        assert beside == []
        assert _share(admission.lease) == nine

    said: list[str] = []
    admitted = threading.Event()

    def large() -> None:
        with host_capacity.host_work_slot(
            state,
            label="consumer gate (slot-20, 942 test files)",
            work=host_capacity.HostWorkClass.DEVELOPMENT,
            say=said.append,
            demand=_demand(942),
            observe_budget=lambda: _BUDGET,
        ) as admission:
            assert admission.lease is not None and admission.lease.cpus == 18
            admitted.set()

    worker = threading.Thread(target=large)
    worker.start()
    assert not admitted.wait(0.3)  # 9 of 18 CPUs are granted: it waits
    path, handle = other
    handle.close()  # the holder ends; its grant is no longer live
    worker.join(300)
    assert admitted.is_set()
    assert said and "waits for consumer gate (slot-17, 9 test files)" in said[0]
    assert not path.exists() and not path.with_suffix(".json").exists()


@pytest.mark.skipif(os.name == "nt", reason="flock semantics per open description")
def test_work_without_a_demand_waits_for_every_share(
    tmp_path: Path, fast_poll: None
) -> None:
    import threading

    state = tmp_path / "host-work"
    state.mkdir()
    path, handle = host_capacity._publish_grant(
        state / "development.lock",
        host_capacity.Lease(2, 5 * _GIB_BYTES, None, "consumer gate"),
    )
    admitted = threading.Event()

    def whole() -> None:
        with host_capacity.host_work_slot(
            state,
            label="landing try run",
            work=host_capacity.HostWorkClass.DEVELOPMENT,
            say=lambda _: None,
        ):
            admitted.set()

    worker = threading.Thread(target=whole)
    worker.start()
    assert not admitted.wait(0.3)
    handle.close()
    path.unlink()
    worker.join(300)
    assert admitted.is_set()


def test_an_abandoned_grant_is_no_share(tmp_path: Path) -> None:
    """A holder that died left its grant; nobody holds its lock."""
    state = tmp_path / "host-work"
    grants = state / "development.grants"
    grants.mkdir(parents=True)
    (grants / "0-1-dead.grant").write_bytes(b"")
    (grants / "0-1-dead.json").write_text(
        '{"label": "gone", "workers": 18, "memory_bytes": 1}', encoding="utf-8"
    )
    said: list[str] = []
    with host_capacity.host_work_slot(
        state,
        label="consumer gate",
        work=host_capacity.HostWorkClass.DEVELOPMENT,
        say=said.append,
        demand=_demand(18),
        observe_budget=lambda: _BUDGET,
    ):
        assert said == []  # the dead holder's 18 workers never made it wait
    assert list(grants.iterdir()) == []

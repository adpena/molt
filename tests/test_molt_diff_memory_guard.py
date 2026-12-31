from __future__ import annotations

from molt.target_python import _parse_target_python_version

from collections.abc import Callable, Mapping
from dataclasses import replace
import importlib.util
import os
import stat
import sys
import time
from pathlib import Path
from types import ModuleType, SimpleNamespace
from typing import Literal

import pytest

from molt import host_capacity, process_model
from tests.process_guard_common import (
    HUNG_CHILD_SOURCE,
    install_module_view,
    install_thread_module_view,
)
from tools import harness_memory_guard, resource_pressure
from tools.compat.backends import BackendExecutionContext, ItemBudget

# These tests fake process data the session sentinel also reads, and resolve
# guard limits the CI plan's exported caps would otherwise decide.
pytestmark = pytest.mark.usefixtures("session_sentinel_paused", "no_ambient_guard_caps")


REPO_ROOT = Path(__file__).resolve().parents[1]
SCRIPT_PATH = REPO_ROOT / "tests" / "molt_diff.py"


@pytest.fixture
def no_ambient_diff_job_caps(monkeypatch: pytest.MonkeyPatch) -> None:
    """Keep memory scheduler assertions independent of disk and job overrides."""
    monkeypatch.setattr(resource_pressure, "disk_latency_s", lambda _directory: 0.001)
    for key in ("MOLT_DIFF_MEM_PER_JOB_GB", "MOLT_DIFF_MAX_JOBS"):
        monkeypatch.delenv(key, raising=False)


def _native_context(
    module: ModuleType,
    budget: ItemBudget | None = None,
    molt_cli_python: str = sys.executable,
) -> BackendExecutionContext:
    """A 3.15 native context; these tests pass environment and budget apart."""
    backends = module.compat_backends
    return backends.BackendExecutionContext(
        molt_cli_python=molt_cli_python,
        target_python=_parse_target_python_version("3.15"),
        build_profile="dev",
        capabilities="",
        environment={},
        budget=budget
        or backends.ItemBudget(backends.TimeoutPolicy.from_environment({}), None),
    )


def _install_native_layout(
    module: ModuleType, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    layout = module.DiffArtifactLayout(
        repo_root=tmp_path,
        artifact_root=tmp_path,
        tmp_root=tmp_path,
        cargo_target_root=tmp_path / "target",
        diff_root=tmp_path / "diff",
        cache_root=tmp_path / "cache",
    )
    monkeypatch.setattr(module, "_apply_memory_limit", lambda: None)
    monkeypatch.setattr(module, "_diff_artifact_layout", lambda **k: layout)


def _load_diff_module():
    spec = importlib.util.spec_from_file_location(
        "molt_diff_memory_guard_under_test", SCRIPT_PATH
    )
    assert spec is not None
    assert spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


@pytest.mark.parametrize("child_returncode", [0, 137])
def test_run_subprocess_keeps_infrastructure_outcome_without_inventing_rss_trip(
    tmp_path, monkeypatch, child_returncode
):
    module = _load_diff_module()
    failure = module.memory_guard.GuardInfrastructureFailure(
        phase="temporary_artifact_custody", details=("invalid retained index",)
    )
    guarded = module.harness_memory_guard.GuardedCompletedProcess(
        ["fixture"],
        child_returncode or module.memory_guard.INFRASTRUCTURE_RETURN_CODE,
        "partial",
        "custody incomplete",
        elapsed_s=0.1,
        child_returncode=child_returncode,
        infrastructure_failure=failure,
        child_stderr="",
    )
    monkeypatch.setattr(
        module, "_memory_guard_trip_outcome", lambda *, environment=None: None
    )
    monkeypatch.setattr(module, "_diff_root", lambda: tmp_path)
    monkeypatch.setattr(module, "_diff_memory_guard_limits", lambda *_: None)
    monkeypatch.setattr(
        module.harness_memory_guard.HarnessExecutionContext,
        "from_env",
        lambda *_args, **_kwargs: SimpleNamespace(
            run=lambda *_args, **_kwargs: guarded
        ),
    )
    events = []
    monkeypatch.setattr(module, "_record_memory_guard_event", events.append)
    result = module._run_subprocess(
        ["fixture"], env={"MOLT_EXT_ROOT": str(tmp_path)}, timeout=5
    )
    assert isinstance(result, module.compat_backends.BackendResult)
    assert result.child_stderr == guarded.child_stderr
    assert result.child_returncode == child_returncode
    assert result.infrastructure_failure is failure
    assert result.stdout == "partial" and result.stderr == "custody incomplete"
    assert events == []


def _configure_guard(
    module,
    monkeypatch,
    tmp_path: Path,
    *,
    process_gb: float,
    tree_gb: float,
    global_gb: float,
) -> object:
    monkeypatch.setenv("MOLT_DIFF_ROOT", str(tmp_path / "diff"))
    monkeypatch.setenv("MOLT_DIFF_TMPDIR", str(tmp_path / "tmp"))
    monkeypatch.setenv("MOLT_DIFF_MAX_PROCESS_RSS_GB", str(process_gb))
    monkeypatch.setenv("MOLT_DIFF_MAX_TOTAL_RSS_GB", str(tree_gb))
    monkeypatch.setenv("MOLT_DIFF_MAX_GLOBAL_RSS_GB", str(global_gb))
    monkeypatch.setenv("MOLT_DIFF_MEMORY_GUARD_POLL_SEC", "0.02")
    guard_root = tmp_path / "diff" / "memory_guard"
    monkeypatch.setenv(
        module._DIFF_MEMORY_GUARD_TRIP_FILE_ENV,
        str(guard_root / "tripped.json"),
    )
    monkeypatch.setenv(
        module._DIFF_MEMORY_GUARD_EVENTS_JSONL_ENV,
        str(guard_root / "events.jsonl"),
    )
    monkeypatch.setenv(
        module._DIFF_MEMORY_GUARD_GLOBAL_SAMPLES_JSONL_ENV,
        str(guard_root / "global_samples.jsonl"),
    )
    config = module._diff_memory_guard_config()
    module._prepare_memory_guard_run(config)
    module._LAST_SENTINEL_SAMPLE_WRITE = 0.0
    return config


def test_differential_capture_preserves_descriptors_and_full_streams(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    module = _load_diff_module()
    _configure_guard(
        module, monkeypatch, tmp_path, process_gb=0.25, tree_gb=0.5, global_gb=1.0
    )
    script = """
import os, stat, sys
if os.name == "posix":
    assert all(stat.S_ISFIFO(os.fstat(fd).st_mode) for fd in (1, 2))
for _ in range(8):
    sys.stdout.buffer.write(b'x' * 65537)
    sys.stderr.buffer.write(b'y' * 65537)
"""
    result = module._run_subprocess(
        [sys.executable, "-c", script], env=os.environ.copy(), timeout=10.0
    )
    assert result.returncode == 0, result.stderr
    assert result.stdout == "x" * (8 * 65537)
    assert result.stderr == "y" * (8 * 65537)


def test_run_subprocess_guard_kills_fast_allocator(tmp_path: Path, monkeypatch) -> None:
    module = _load_diff_module()
    _configure_guard(
        module,
        monkeypatch,
        tmp_path,
        process_gb=0.03,
        tree_gb=0.20,
        global_gb=0.30,
    )
    script = (
        """
import time
chunks = []
for _ in range(16):
    chunks.append(bytearray(4 * 1024 * 1024))
    time.sleep(0.02)
"""
        + HUNG_CHILD_SOURCE
    )

    result = module._run_subprocess(
        [sys.executable, "-c", script],
        env=os.environ.copy(),
        timeout=10.0,
    )

    assert result.returncode == module._DIFF_MEMORY_GUARD_RETURN_CODE
    assert "molt_diff memory guard: RSS limit exceeded" in result.stderr


def test_run_subprocess_guard_accounts_recursive_children(
    tmp_path: Path, monkeypatch
) -> None:
    module = _load_diff_module()
    _configure_guard(
        module,
        monkeypatch,
        tmp_path,
        process_gb=0.08,
        tree_gb=0.08,
        global_gb=0.30,
    )
    child = "buf = bytearray(36 * 1024 * 1024)\n" + HUNG_CHILD_SOURCE
    script = f"""
import subprocess
import sys
children = [
    subprocess.Popen([sys.executable, "-c", {child!r}])
    for _ in range(2)
]
try:
    for proc in children:
        proc.wait()
finally:
    for proc in children:
        proc.kill()
"""

    result = module._run_subprocess(
        [sys.executable, "-c", script],
        env=os.environ.copy(),
        timeout=10.0,
    )

    assert result.returncode == module._DIFF_MEMORY_GUARD_RETURN_CODE
    assert "scope=process_tree" in result.stderr


def test_shared_sentinel_kills_cumulative_parallel_trees(
    tmp_path: Path, monkeypatch
) -> None:
    module = _load_diff_module()
    _configure_guard(
        module,
        monkeypatch,
        tmp_path,
        process_gb=1.0,
        tree_gb=1.0,
        global_gb=0.06,
    )
    groups = [
        module.process_sentinel.ProcessGroup(
            pgid=200,
            matched=True,
            samples=(
                module.memory_guard.ProcessSample(
                    200, 1, 36 * 1024, "molt.cli build a", pgid=200, started_at_ns=1000
                ),
            ),
        ),
        module.process_sentinel.ProcessGroup(
            pgid=300,
            matched=True,
            samples=(
                module.memory_guard.ProcessSample(
                    300, 1, 36 * 1024, "molt.cli build b", pgid=300, started_at_ns=2000
                ),
            ),
        ),
    ]
    terminated: list[int] = []

    def fake_terminate_group(
        pgid: int,
        *,
        grace: float,
        expected_identities: object,
    ) -> None:
        del grace, expected_identities
        terminated.append(pgid)

    module.harness_memory_guard._TERMINATED_PGIDS.clear()
    monkeypatch.setattr(
        module.harness_memory_guard.process_sentinel,
        "process_groups",
        lambda *args, **kwargs: groups,
    )
    monkeypatch.setattr(
        module.harness_memory_guard.process_sentinel,
        "terminate_group",
        fake_terminate_group,
    )
    sentinel = module.harness_memory_guard.repo_process_sentinel(
        repo_root=REPO_ROOT,
        artifact_root=tmp_path / "diff",
        label="unit-diff",
        limits=module._diff_memory_guard_limits(),
        on_scan=module._record_memory_guard_sentinel_sample,
        on_violation=module._record_memory_guard_sentinel_violation,
    )

    sentinel.scan_once()

    assert terminated == [200, 300]
    assert module._memory_guard_trip_outcome() is not None
    evidence = module.harness_outcomes.read_suite_trip(module.os.environ)
    assert evidence is not None and evidence.infrastructure_failure is None
    assert {trip.victim_pgid for trip in evidence.trips} == {200, 300}


def test_memory_guard_clamps_parallel_jobs(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, no_ambient_diff_job_caps: None
) -> None:
    module = _load_diff_module()
    config = _configure_guard(
        module,
        monkeypatch,
        tmp_path,
        process_gb=0.02,
        tree_gb=0.03,
        global_gb=0.07,
    )

    # One 0.03 GB job fills the 0.03 GB tree; dividing the 0.07 GB global
    # budget instead admitted two jobs whose budgets overflow the tree.
    assert module._constrain_jobs_for_memory_guard(16, config=config, log=False) == 1


def test_memory_guard_jsonl_rotation_preserves_recent_file(
    tmp_path: Path, monkeypatch
) -> None:
    module = _load_diff_module()
    path = tmp_path / "global_samples.jsonl"
    monkeypatch.setenv("MOLT_DIFF_MEMORY_GUARD_MAX_SAMPLE_MB", "0.001")
    path.write_text("x" * 1024, encoding="utf-8")

    module._append_memory_guard_jsonl(path, {"event": "sample", "total_gb": 1.0})

    assert path.with_name("global_samples.jsonl.1").exists()
    payload = path.read_text(encoding="utf-8")
    assert '"event": "sample"' in payload
    assert '"total_gb": 1.0' in payload


def test_memory_guard_sample_interval_env_is_bounded(monkeypatch) -> None:
    module = _load_diff_module()
    monkeypatch.setenv("MOLT_DIFF_MEMORY_GUARD_SAMPLE_INTERVAL_SEC", "120")

    assert module._diff_memory_guard_sample_interval_sec() == 60.0


def test_diff_memory_guard_defaults_are_adaptive(monkeypatch) -> None:
    module = _load_diff_module()
    monkeypatch.setenv("MOLT_DIFF_MEMORY_TOTAL_GB", "128")
    monkeypatch.setenv("MOLT_DIFF_MEMORY_AVAILABLE_GB", "96")
    monkeypatch.delenv("MOLT_DIFF_MAX_GLOBAL_RSS_GB", raising=False)
    monkeypatch.delenv("MOLT_DIFF_MAX_GLOBAL_RSS_GB", raising=False)
    monkeypatch.delenv("MOLT_DIFF_MAX_TOTAL_RSS_GB", raising=False)
    monkeypatch.delenv("MOLT_DIFF_MAX_TOTAL_RSS_GB", raising=False)
    monkeypatch.delenv("MOLT_DIFF_MAX_PROCESS_RSS_GB", raising=False)

    config = module._diff_memory_guard_config()

    assert config.global_gb == pytest.approx(85.6704)
    assert config.max_tree_gb == pytest.approx(51.40224)
    assert config.max_process_gb == pytest.approx(46.262016)
    assert config.child_rlimit_gb == pytest.approx(46.262016)


def test_diff_memory_guard_refresh_accounts_active_tree_rss(monkeypatch) -> None:
    module = _load_diff_module()
    monkeypatch.setenv("MOLT_DIFF_MEMORY_TOTAL_GB", "128")
    monkeypatch.setenv("MOLT_DIFF_MEMORY_AVAILABLE_GB", "46")
    monkeypatch.delenv("MOLT_DIFF_MAX_GLOBAL_RSS_GB", raising=False)
    monkeypatch.delenv("MOLT_DIFF_MAX_GLOBAL_RSS_GB", raising=False)
    monkeypatch.delenv("MOLT_DIFF_MAX_TOTAL_RSS_GB", raising=False)
    monkeypatch.delenv("MOLT_DIFF_MAX_TOTAL_RSS_GB", raising=False)
    monkeypatch.delenv("MOLT_DIFF_MAX_PROCESS_RSS_GB", raising=False)

    config = module._diff_memory_guard_config(accounted_rss_kb=50 * 1024 * 1024)

    assert config.global_gb == pytest.approx(85.6704)
    assert config.max_tree_gb == pytest.approx(51.40224)
    assert config.max_process_gb == pytest.approx(46.262016)
    assert config.child_rlimit_gb == pytest.approx(46.262016)


def test_shared_sentinel_refreshes_limits_from_active_tree_rss(
    tmp_path: Path, monkeypatch
) -> None:
    module = _load_diff_module()
    monkeypatch.setenv("MOLT_DIFF_ROOT", str(tmp_path / "diff"))
    monkeypatch.setenv("MOLT_DIFF_MEMORY_TOTAL_GB", "128")
    monkeypatch.setenv("MOLT_DIFF_MEMORY_AVAILABLE_GB", "46")
    monkeypatch.delenv("MOLT_DIFF_MAX_GLOBAL_RSS_GB", raising=False)
    monkeypatch.delenv("MOLT_DIFF_MAX_GLOBAL_RSS_GB", raising=False)
    monkeypatch.delenv("MOLT_DIFF_MAX_TOTAL_RSS_GB", raising=False)
    monkeypatch.delenv("MOLT_DIFF_MAX_TOTAL_RSS_GB", raising=False)
    monkeypatch.delenv("MOLT_DIFF_MAX_PROCESS_RSS_GB", raising=False)
    module._prepare_memory_guard_run(module._diff_memory_guard_config())
    module._LAST_SENTINEL_SAMPLE_WRITE = 0.0
    gb = 1024 * 1024
    groups = [
        module.process_sentinel.ProcessGroup(
            pgid=200,
            matched=True,
            samples=(
                module.memory_guard.ProcessSample(200, 1, 1 * gb, "root", pgid=200),
                module.memory_guard.ProcessSample(
                    201, 200, 25 * gb, "rustc-a", pgid=200
                ),
                module.memory_guard.ProcessSample(
                    202, 200, 24 * gb, "rustc-b", pgid=200
                ),
            ),
        )
    ]
    sample_payloads: list[dict[str, object]] = []
    monkeypatch.setattr(
        module.harness_memory_guard.process_sentinel,
        "process_groups",
        lambda *args, **kwargs: groups,
    )
    monkeypatch.setattr(
        module,
        "_record_memory_guard_sample",
        lambda payload: sample_payloads.append(payload),
    )
    sentinel = module.harness_memory_guard.repo_process_sentinel(
        repo_root=REPO_ROOT,
        artifact_root=tmp_path / "diff",
        label="unit-diff-refresh",
        limits=module._diff_memory_guard_limits(),
        on_scan=module._record_memory_guard_sentinel_sample,
        on_violation=module._record_memory_guard_sentinel_violation,
    )

    sentinel.scan_once()

    assert not (tmp_path / "diff" / "memory_guard" / "tripped.json").exists()
    assert sample_payloads
    limits = sample_payloads[-1]["limits"]
    assert isinstance(limits, dict)
    assert limits["max_global_rss_gb"] == pytest.approx(85.6704)


def test_diff_scheduler_measures_writer_filesystems(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    module = _load_diff_module()
    build = tmp_path / "build"
    cache = tmp_path / "cache"
    build.mkdir()
    cache.mkdir()
    layout = module.DiffArtifactLayout(
        repo_root=tmp_path,
        artifact_root=tmp_path,
        diff_root=build / "results",
        tmp_root=build / "temporary",
        cargo_target_root=build / "target",
        cache_root=build / "default-cache",
    )
    monkeypatch.setattr(module, "_diff_artifact_layout", lambda: layout)
    monkeypatch.setenv("TMPDIR", str(tmp_path / "unrelated"))
    monkeypatch.setenv("MOLT_CACHE", str(cache))
    original_stat = Path.stat

    def writer_stat(path: Path, *, follow_symlinks: bool = True) -> os.stat_result:
        result = original_stat(path, follow_symlinks=follow_symlinks)
        if path == cache:
            fields = list(result)
            fields[stat.ST_DEV] = result.st_dev + 1
            return os.stat_result(fields)
        return result

    monkeypatch.setattr(Path, "stat", writer_stat)
    sampled: list[Path] = []

    def latency(directory: str) -> float:
        sampled.append(Path(directory))
        return 0.12 if Path(directory) == cache else 0.001

    monkeypatch.setattr(resource_pressure, "disk_latency_s", latency)
    config = module._diff_memory_guard_config()
    for _ in range(2):
        assert module._diff_resource_pressure_plan(config).disk_latency_s == 0.12
    assert sampled == [build, cache]
    assert not layout.diff_root.exists()


def test_diff_scheduler_uses_memory_scaled_job_budget(
    monkeypatch: pytest.MonkeyPatch, no_ambient_diff_job_caps: None
) -> None:
    module = _load_diff_module()
    monkeypatch.setenv("MOLT_DIFF_MEMORY_TOTAL_GB", "128")
    monkeypatch.setenv("MOLT_DIFF_MEMORY_AVAILABLE_GB", "96")
    monkeypatch.setattr(host_capacity, "cpu_count", lambda: 12)

    config = module._diff_memory_guard_config()

    # 7 jobs x 7.1392 GB = 49.97 GB fits the 51.40 GB tree; 8 would not.
    assert config.max_tree_gb == pytest.approx(51.40224)
    assert module._memory_guard_scheduler_per_job_gb(config) == pytest.approx(7.1392)
    assert module._memory_guard_max_jobs(config) == 7
    assert module._default_jobs() == 7
    payload = module._config_payload(config)
    assert payload["resource_pressure"]["schema"] == "molt.resource_pressure.v2"
    assert payload["resource_pressure"]["diff"]["max_jobs"] == 7


def test_diff_default_jobs_use_guard_budget_under_memory_pressure(
    monkeypatch: pytest.MonkeyPatch, no_ambient_diff_job_caps: None
) -> None:
    module = _load_diff_module()
    monkeypatch.setenv("MOLT_DIFF_MEMORY_TOTAL_GB", "128")
    monkeypatch.setenv("MOLT_DIFF_MEMORY_AVAILABLE_GB", "32")
    monkeypatch.setattr(host_capacity, "cpu_count", lambda: 64)

    config = module._diff_memory_guard_config()

    assert config.global_gb == pytest.approx(23.5904)
    assert config.max_tree_gb == pytest.approx(14.15424)
    assert module._memory_guard_scheduler_per_job_gb(config) == pytest.approx(1.0)
    assert module._memory_guard_max_jobs(config) == 14
    assert module._default_jobs() == 14
    monkeypatch.setenv("MOLT_DIFF_MAX_JOBS", "3")
    assert module._default_jobs() == 3
    assert module._constrain_jobs_for_memory_guard(10, config=config) == 3


def test_diff_jobs_fit_the_tree_budget_of_the_guard_that_wraps_the_suite(
    monkeypatch: pytest.MonkeyPatch,
    generous_host_memory: None,
    no_ambient_diff_job_caps: None,
) -> None:
    # HF-105: a guard whose tree budget was 37.7 GB wrapped a differential run
    # that sized its parallelism from the global budget; the guard killed the
    # whole tree at 37.7 GB. The wrapping guard and the suite read the shared
    # limits, so the suite's jobs must fit that same tree.
    module = _load_diff_module()
    monkeypatch.setenv("MOLT_DIFF_MEMORY_TOTAL_GB", "128")
    monkeypatch.setenv("MOLT_DIFF_MEMORY_AVAILABLE_GB", "96")
    for name in ("PROCESS", "TOTAL", "GLOBAL"):
        monkeypatch.delenv(f"MOLT_DIFF_MAX_{name}_RSS_GB", raising=False)
    monkeypatch.setenv("MOLT_MAX_PROCESS_RSS_GB", "30")
    monkeypatch.setenv("MOLT_MAX_TOTAL_RSS_GB", "37.7")
    monkeypatch.setenv("MOLT_MAX_GLOBAL_RSS_GB", "63")
    monkeypatch.setattr(host_capacity, "cpu_count", lambda: 18)
    outer = module.harness_memory_guard.limits_from_env("MOLT_HARNESS", os.environ)

    config = module._diff_memory_guard_config()
    jobs = module._default_jobs()
    per_job = module._memory_guard_scheduler_per_job_gb(config)

    tree = outer.max_total_rss_gb
    assert tree == pytest.approx(37.7)
    assert config.max_tree_gb == pytest.approx(tree)
    # The most jobs whose per-job budgets fit the tree, and fewer than the
    # global division admitted, which is what overran the tree.
    assert jobs * per_job <= tree < (jobs + 1) * per_job
    assert int(config.global_gb // per_job) > jobs


def test_diff_memory_guard_inherits_shared_parent_overrides(monkeypatch) -> None:
    module = _load_diff_module()
    # The guard lowers every limit to the host's available memory; a large
    # host keeps these overrides from meeting that floor on a small runner.
    monkeypatch.setenv("MOLT_DIFF_MEMORY_TOTAL_GB", "128")
    monkeypatch.setenv("MOLT_DIFF_MEMORY_AVAILABLE_GB", "96")
    monkeypatch.delenv("MOLT_DIFF_MAX_PROCESS_RSS_GB", raising=False)
    monkeypatch.delenv("MOLT_DIFF_MAX_TOTAL_RSS_GB", raising=False)
    monkeypatch.delenv("MOLT_DIFF_MAX_GLOBAL_RSS_GB", raising=False)
    monkeypatch.delenv("MOLT_DIFF_MAX_GLOBAL_RSS_GB", raising=False)
    monkeypatch.setenv("MOLT_MAX_PROCESS_RSS_GB", "7")
    monkeypatch.setenv("MOLT_MAX_TOTAL_RSS_GB", "8")
    monkeypatch.setenv("MOLT_MAX_GLOBAL_RSS_GB", "9")
    monkeypatch.setenv("MOLT_CHILD_RLIMIT_GB", "10")

    config = module._diff_memory_guard_config()

    assert config.max_process_gb == pytest.approx(7)
    assert config.max_tree_gb == pytest.approx(8)
    assert config.global_gb == pytest.approx(9)
    assert config.child_rlimit_gb == pytest.approx(10)


def test_diff_memory_guard_family_overrides_parent_controls(monkeypatch) -> None:
    module = _load_diff_module()
    # The guard lowers every limit to the host's available memory; a large
    # host keeps these overrides from meeting that floor on a small runner.
    monkeypatch.setenv("MOLT_DIFF_MEMORY_TOTAL_GB", "128")
    monkeypatch.setenv("MOLT_DIFF_MEMORY_AVAILABLE_GB", "96")
    monkeypatch.setenv("MOLT_MAX_PROCESS_RSS_GB", "7")
    monkeypatch.setenv("MOLT_MAX_TOTAL_RSS_GB", "8")
    monkeypatch.setenv("MOLT_MAX_GLOBAL_RSS_GB", "9")
    monkeypatch.setenv("MOLT_CHILD_RLIMIT_GB", "10")
    monkeypatch.setenv("MOLT_DIFF_MAX_PROCESS_RSS_GB", "3")
    monkeypatch.setenv("MOLT_DIFF_MAX_TOTAL_RSS_GB", "4")
    monkeypatch.setenv("MOLT_DIFF_MAX_GLOBAL_RSS_GB", "5")
    monkeypatch.setenv("MOLT_DIFF_CHILD_RLIMIT_GB", "6")

    config = module._diff_memory_guard_config()

    assert config.max_process_gb == pytest.approx(3)
    assert config.max_tree_gb == pytest.approx(4)
    assert config.global_gb == pytest.approx(5)
    assert config.child_rlimit_gb == pytest.approx(6)


def test_diff_memory_guard_global_disable_is_ignored(monkeypatch) -> None:
    module = _load_diff_module()
    monkeypatch.setenv("MOLT_MEMORY_GUARD", "0")
    monkeypatch.delenv("MOLT_DIFF_MEMORY_GUARD", raising=False)

    assert module._diff_memory_guard_enabled() is True

    monkeypatch.setenv("MOLT_DIFF_MEMORY_GUARD", "0")
    assert module._diff_memory_guard_enabled() is True


def test_diff_stdlib_profile_ignores_ambient_build_profile() -> None:
    module = _load_diff_module()
    profile = module.compat_backends.stdlib_profile_from_environment(
        {
            "MOLT_STDLIB_PROFILE": "micro",
        }
    )

    assert profile is None


def test_diff_stdlib_profile_rejects_invalid_values() -> None:
    module = _load_diff_module()
    with pytest.raises(ValueError, match="must be 'micro' or 'full'"):
        module.compat_backends.stdlib_profile_from_environment(
            {"MOLT_DIFF_STDLIB_PROFILE": "wide"}
        )


def test_metadata_stdlib_profile_is_validated(tmp_path: Path) -> None:
    module = _load_diff_module()
    source = tmp_path / "case.py"

    source.write_text("# MOLT_META: stdlib_profile=full\n", encoding="utf-8")
    assert module.test_policy.parse_metadata(source).stdlib_profile == "full"

    source.write_text("# MOLT_META: stdlib_profile=wide\n", encoding="utf-8")
    with pytest.raises(
        ValueError, match="MOLT_META stdlib_profile contains unknown values: wide"
    ):
        module.test_policy.parse_metadata(source)

    source.write_text("# MOLT_META: stdlib_profile=full,micro\n", encoding="utf-8")
    with pytest.raises(
        ValueError, match="MOLT_META stdlib_profile must select exactly one value"
    ):
        module.test_policy.parse_metadata(source)


def test_diff_rlimit_defaults_to_adaptive_process_budget(monkeypatch) -> None:
    module = _load_diff_module()
    monkeypatch.setenv("MOLT_DIFF_MEMORY_TOTAL_GB", "128")
    monkeypatch.setenv("MOLT_DIFF_MEMORY_AVAILABLE_GB", "96")
    monkeypatch.delenv("MOLT_DIFF_CHILD_RLIMIT_GB", raising=False)

    config = module._diff_memory_guard_config()

    assert config.child_rlimit_gb == pytest.approx(config.max_process_gb)
    assert module._memory_limit_bytes() == config.child_rlimit_kb * 1024
    assert module._memory_limit_bytes() == config.max_process_kb * 1024


@pytest.mark.parametrize(
    "value,threshold,expected",
    [
        (None, None, False),
        ("", None, False),
        ("0", None, False),
        ("off", None, False),
        ("1", None, True),
        (None, "1024", True),
        ("", "1024", True),
        ("1", "1024", True),
        (None, "0", False),
        (None, "-1", False),
        (None, "invalid", False),
    ],
)
def test_diff_measure_rss_requires_explicit_profiling(
    monkeypatch, value, threshold, expected
):
    module = _load_diff_module()
    if value is None:
        monkeypatch.delenv("MOLT_DIFF_MEASURE_RSS", raising=False)
    else:
        monkeypatch.setenv("MOLT_DIFF_MEASURE_RSS", value)
    if threshold is None:
        monkeypatch.delenv("MOLT_DIFF_MAX_RSS_KB", raising=False)
    else:
        monkeypatch.setenv("MOLT_DIFF_MAX_RSS_KB", threshold)
    assert module._diff_measure_rss() is expected


@pytest.mark.parametrize("value", ["0", "false", "no", "off"])
def test_diff_measure_rss_rejects_threshold_with_explicit_profiling_off(
    monkeypatch, value
):
    module = _load_diff_module()
    monkeypatch.setenv("MOLT_DIFF_MEASURE_RSS", value)
    monkeypatch.setenv("MOLT_DIFF_MAX_RSS_KB", "1024")
    with pytest.raises(ValueError, match="MOLT_DIFF_MAX_RSS_KB requires RSS profiling"):
        module._diff_measure_rss()


def _frontend_host(monkeypatch, module, tmp_path, *, harness: str) -> str:
    """Pin the harness interpreter's path and release for one test."""
    selected = str(tmp_path / "harness-python")
    install_module_view(monkeypatch, "sys", sys, module, executable=selected)
    install_module_view(
        monkeypatch,
        "platform",
        module.platform,
        module,
        python_version=lambda: harness,
        python_implementation=lambda: "CPython",
    )
    monkeypatch.setattr(
        module,
        "_run_metadata_probe",
        lambda *a, **k: pytest.fail("frontend selection must not probe"),
    )
    return selected


def test_compiler_frontend_is_the_harness_when_it_is_the_oracle_release(
    tmp_path, monkeypatch
):
    from molt import checkout_provisioning
    from molt.python_interpreter import PythonInterpreterRequest

    module = _load_diff_module()
    selected = _frontend_host(monkeypatch, module, tmp_path, harness="3.12.15")
    monkeypatch.setattr(
        checkout_provisioning,
        "ensure_python_release",
        lambda *a, **k: pytest.fail("the harness release needs no image"),
    )
    frontend = module._compiler_frontend("3.12.15", PythonInterpreterRequest(3, 12, 15))
    assert frontend == module.compat_backends.CompilerFrontend(selected, "3.12.15")


def test_compiler_frontend_selects_the_image_of_a_newer_release(tmp_path, monkeypatch):
    from molt import checkout_provisioning
    from molt.uv_environment import python_path as environment_python_path
    from molt.python_interpreter import PythonInterpreterRequest

    module = _load_diff_module()
    _frontend_host(monkeypatch, module, tmp_path, harness="3.12.15")
    image = tmp_path / "image"
    calls = []

    def ensure_python_release(checkout, environ, request):
        calls.append((checkout, request))
        return checkout_provisioning.Ensured("uv-environment", False, 0.0, image)

    monkeypatch.setattr(
        checkout_provisioning, "ensure_python_release", ensure_python_release
    )
    release = PythonInterpreterRequest(3, 13, 17)
    frontend = module._compiler_frontend("3.13.17", release)
    assert calls == [(module._repo_root(), release)]
    assert frontend == module.compat_backends.CompilerFrontend(
        str(environment_python_path(image)), "3.13.17", image
    )


@pytest.mark.parametrize("oracle", ["3.13.18", "3.13.16"])
def test_compiler_frontend_refuses_an_oracle_off_the_selected_release(
    tmp_path, monkeypatch, oracle
):
    from molt import checkout_provisioning
    from molt.python_interpreter import PythonInterpreterError, PythonInterpreterRequest

    module = _load_diff_module()
    _frontend_host(monkeypatch, module, tmp_path, harness="3.12.15")
    monkeypatch.setattr(
        checkout_provisioning,
        "ensure_python_release",
        lambda *a, **k: pytest.fail("an off-release oracle must not publish an image"),
    )
    with pytest.raises(PythonInterpreterError) as refused:
        module._compiler_frontend(oracle, PythonInterpreterRequest(3, 13, 17))
    message = str(refused.value)
    assert f"CPython {oracle}" in message and "CPython 3.13.17" in message
    assert "--python-version" in message


def test_compiler_environment_projects_the_image_only(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from molt.uv_environment import bytecode_prefix as environment_bytecode_prefix

    module = _load_diff_module()
    image = tmp_path / "image"
    harness = {
        "UV_PROJECT_ENVIRONMENT": str(tmp_path / "harness"),
        "PYTHONPYCACHEPREFIX": str(tmp_path / "harness" / "bytecode"),
        "MOLT_CAPABILITY_TIER": "none",
    }

    def context(root):
        return module.compat_backends.BackendExecutionContext(
            molt_cli_python=str(tmp_path / "python"),
            target_python=_parse_target_python_version("3.13"),
            build_profile="dev",
            capabilities="",
            environment=harness,
            budget=module.compat_backends.ItemBudget(
                module.compat_backends.TimeoutPolicy.from_environment({}), None
            ),
            compiler_environment_root=root,
        )

    assert module.compat_backends.compiler_environment(context(None), harness) == (
        harness
    )
    # The suite's jobs share the host with the peers of the suite itself.
    monkeypatch.setenv("MOLT_HOST_SHARED_JOBS", "2")
    monkeypatch.setattr(module.compat_backends, "_suite_jobs", 3)
    shared = module.compat_backends.compiler_environment(context(None), harness)
    assert shared["MOLT_HOST_SHARED_JOBS"] == "6"
    monkeypatch.setattr(module.compat_backends, "_suite_jobs", 1)
    projected = module.compat_backends.compiler_environment(context(image), harness)
    assert projected["UV_PROJECT_ENVIRONMENT"] == str(image)
    assert projected["VIRTUAL_ENV"] == str(image)
    assert projected["PYTHONPYCACHEPREFIX"] == str(environment_bytecode_prefix(image))
    assert "PYTHONDONTWRITEBYTECODE" not in projected
    assert projected["UV_NO_SYNC"] == "1"
    assert projected["MOLT_CAPABILITY_TIER"] == "none"
    with pytest.raises(TypeError, match="absolute path"):
        context(Path("relative-image"))


@pytest.mark.parametrize(
    "platform,measure",
    [
        ("linux", False),
        ("darwin", False),
        ("win32", False),
        ("linux", True),
        ("darwin", True),
        ("linux", None),
    ],
)
def test_native_profiling_wraps_guarded_commands_only_when_requested(
    tmp_path, monkeypatch, platform, measure
):
    module = _load_diff_module()
    monkeypatch.delenv("MOLT_DIFF_MEASURE_RSS", raising=False)
    monkeypatch.delenv("MOLT_DIFF_MAX_RSS_KB", raising=False)
    if measure:
        monkeypatch.setenv("MOLT_DIFF_MEASURE_RSS", "1")
    elif measure is None:
        monkeypatch.setenv("MOLT_DIFF_MAX_RSS_KB", "1024")
    # The execution context names the compiler interpreter; sys gives the host.
    install_module_view(monkeypatch, "sys", sys, module, platform=platform)
    source = tmp_path / "program.py"
    source.write_text("print('guest')\n", encoding="utf-8")
    _install_native_layout(module, tmp_path, monkeypatch)
    monkeypatch.setattr(module, "_diff_batch_compile_server_enabled", lambda: False)
    monkeypatch.setattr(module, "_memory_guard_trip_outcome", lambda **k: None)
    monkeypatch.setattr(module, "_diff_memory_guard_limits", lambda *_: None)
    looked_up = []

    def time_tool():
        looked_up.append(True)
        return "/fixture/time"

    monkeypatch.setattr(module, "_time_tool", time_tool)
    calls = []

    def observe(command, **kwargs):
        calls.append(command)
        return module.harness_memory_guard.GuardedCompletedProcess(
            command,
            0,
            b"guest\n",
            b"",
            elapsed_s=0.1,
            child_returncode=0,
            child_stderr=b"",
        )

    monkeypatch.setattr(
        module.harness_memory_guard.HarnessExecutionContext,
        "from_env",
        lambda *a, **k: SimpleNamespace(run=observe),
    )
    outcome = module._run_molt_owned(
        str(source),
        build_only=False,
        build_profile="dev",
        daemon_enabled=False,
        no_cache=False,
        rebuild=False,
        extra_env=None,
        execution_context=_native_context(module, molt_cli_python="fixture-python"),
        output_root=tmp_path,
        environment={"MOLT_EXT_ROOT": str(tmp_path)},
        budget=module.compat_backends.ItemBudget(
            module.compat_backends.TimeoutPolicy.from_environment({}), None
        ),
    )
    binary = str(tmp_path / "program_molt")
    assert outcome.returncode == 0 and outcome.stdout == "guest\n"
    assert len(calls) == 2  # Both phases still pass through the mandatory guard.
    if measure is not False:
        option = "-l" if platform == "darwin" else "-v"
        for command, phase in zip(calls, ("build", "run"), strict=True):
            assert command[:4] == [
                "/fixture/time",
                option,
                "-o",
                str(tmp_path / "metrics" / f"{phase}.time"),
            ]
        assert calls[0][4] == "fixture-python" and calls[1][4:] == [binary]
        assert looked_up == [True, True]
    else:
        assert calls[0][0] == "fixture-python" and calls[1] == [binary]
        assert looked_up == []
        assert not (tmp_path / "metrics").exists()


def test_popen_group_kwargs_applies_child_rlimit(monkeypatch) -> None:
    module = _load_diff_module()
    if module.os.name == "nt":
        return
    applied: list[int] = []
    monkeypatch.setenv("MOLT_DIFF_MAX_PROCESS_RSS_GB", "0.5")
    monkeypatch.setenv("MOLT_DIFF_MAX_TOTAL_RSS_GB", "1.0")
    monkeypatch.setenv("MOLT_DIFF_MAX_GLOBAL_RSS_GB", "2.0")
    monkeypatch.setenv("MOLT_DIFF_CHILD_RLIMIT_GB", "0.5")
    monkeypatch.setattr(
        module.memory_guard,
        "child_rss_limit_preexec",
        lambda limit_kb: lambda: applied.append(limit_kb),
    )

    kwargs = module._popen_group_kwargs()

    assert kwargs["start_new_session"] is True
    assert callable(kwargs["preexec_fn"])
    kwargs["preexec_fn"]()
    assert applied == [512 * 1024]


def test_popen_group_kwargs_can_disable_child_rlimit(monkeypatch) -> None:
    module = _load_diff_module()
    if module.os.name == "nt":
        return
    monkeypatch.setenv("MOLT_DIFF_MEMORY_GUARD", "1")
    monkeypatch.setenv("MOLT_DIFF_CHILD_RLIMIT_GB", "0")

    kwargs = module._popen_group_kwargs()

    assert kwargs == {"start_new_session": True}


def test_popen_group_kwargs_keeps_child_rlimit_when_guard_disabled(
    monkeypatch,
) -> None:
    module = _load_diff_module()
    if module.os.name == "nt":
        return
    monkeypatch.setenv("MOLT_DIFF_MEMORY_GUARD", "0")

    kwargs = module._popen_group_kwargs()

    assert kwargs["start_new_session"] is True
    assert ("preexec_fn" in kwargs) == (
        module.memory_guard.child_rss_limit_preexec(1024) is not None
    )


def test_run_subprocess_preserves_signal_diagnostic(
    tmp_path: Path,
    monkeypatch,
) -> None:
    module = _load_diff_module()
    monkeypatch.setenv("MOLT_DIFF_ROOT", str(tmp_path / "diff"))
    monkeypatch.setenv("MOLT_DIFF_TMPDIR", str(tmp_path / "tmp"))
    monkeypatch.setenv("MOLT_DIFF_MEMORY_GUARD", "0")

    signal_script = (
        "import os; os._exit(137)"
        if os.name == "nt"
        else "import os, signal; os.kill(os.getpid(), signal.SIGKILL)"
    )
    result = module._run_subprocess(
        [
            sys.executable,
            "-c",
            signal_script,
        ],
        env=os.environ.copy(),
        timeout=5,
    )

    assert module.memory_guard.exit_signal_payload(result.returncode) is not None
    assert "memory_guard: command exited with SIGKILL" in result.stderr


@pytest.mark.parametrize("identified", [False, True])
def test_suite_trip_partial_births_preserve_identified_victims(
    monkeypatch, tmp_path, identified
):
    import json

    module = _load_diff_module()
    marker = tmp_path / "trip.json"
    entry = _suite_trip_entry()
    samples = entry["shared_sentinel_event"]["violation"]["process_samples"]
    samples[:] = ([{"pid": 11, "started_at_ns": 1000}] if identified else []) + [
        {"pid": 12, "started_at_ns": None},
        {"pid": 13},
        {"pid": True, "started_at_ns": 3000},
        {"pid": 14, "started_at_ns": False},
        None,
    ]
    marker.write_text(
        json.dumps({"event": "guard_tripped", "trips": [entry]}), encoding="utf-8"
    )
    evidence = module.harness_outcomes.read_suite_trip({}, path=marker)
    assert evidence is not None
    if not identified:
        assert evidence.infrastructure_failure.phase == "rss_trip_evidence"
        assert "omitted 5 samples" in evidence.message
        return
    assert evidence.infrastructure_failure is None
    assert evidence.trips[0].process_identities == ((11, 1000),)
    assert evidence.trips[0].unidentified_samples == 5
    assert "omitted 5 unidentified victim samples" in evidence.message
    module.harness_outcomes.publish_suite_trip(marker, entry)
    result = module.compat_backends.suite_trip_outcome(evidence)
    assert result.rss_limit_exceeded and result.returncode == 137
    assert "omitted 5 unidentified victim samples" in result.stderr


@pytest.mark.parametrize("protocol_death", [False, True])
@pytest.mark.parametrize(
    "case",
    [
        "server",
        "descendant",
        "old_trip",
        "old_descendant",
        "reused",
        "unknown_birth",
        "unrelated",
        "timeout",
        "success",
        "malformed",
    ],
)
def test_batch_suite_trip_uses_submitted_request_custody_before_shutdown(
    monkeypatch, tmp_path, protocol_death, case
):
    from tools.batch_compile_client import (
        BatchCompileRequestCustody,
        BatchCompileResponse,
    )

    module = _load_diff_module()
    marker = tmp_path / "trip.json"
    monkeypatch.setattr(module, "_diff_memory_guard_trip_file", lambda: marker)
    monkeypatch.setenv(module._DIFF_MEMORY_GUARD_TRIP_FILE_ENV, str(marker))
    requests = []
    submitted_environments = []
    shutdown = []
    environment = {module._DIFF_MEMORY_GUARD_TRIP_FILE_ENV: str(marker)}
    child = module.memory_guard.GuardedChildProcess(
        11,
        11,
        11,
        ("batch",),
        "fixture",
        None if case == "unknown_birth" else 1000,
    )
    descendant = case in {"descendant", "old_descendant"}
    victim = 22 if descendant or case == "unrelated" else 11
    born = 2000 if victim == 22 else 1001 if case == "reused" else 1000
    entry = _suite_trip_entry(victim, born)
    event = entry["shared_sentinel_event"]
    event["observed_at_ns"] = 90 if case == "old_trip" else 120
    event["termination_claimed_at_ns"] = event["observed_at_ns"]
    if descendant:
        event["custody_ancestry"] = [
            {
                "pid": victim,
                "started_at_ns": born,
                "admitted_at_ns": 90 if case == "old_descendant" else 110,
                "ancestors": [{"pid": 11, "started_at_ns": 1000}],
            }
        ]

    class Client:
        # Same keyword boundary as BatchCompileServerClient.request.
        def request(
            self,
            op: str,
            *,
            params: Mapping[str, object] | None = None,
            env_overrides: Mapping[str, str] | None = None,
            timeout: float,
            deadline_clock: Callable[[], float] | None,
        ) -> BatchCompileResponse:
            requests.append(op)
            submitted_environments.append(env_overrides)
            if case == "malformed":
                marker.write_text("invalid JSON", encoding="utf-8")
            else:
                module.harness_outcomes.publish_suite_trip(marker, entry)
            if case == "timeout":
                raise TimeoutError("request deadline")
            rc = 0 if case == "success" else 1
            custody = BatchCompileRequestCustody(
                child, 100, rc, request_finished_at_ns=200
            )
            if protocol_death and case != "success":
                error = RuntimeError("response pipe closed")
                error.batch_request_custody = custody
                raise error
            return BatchCompileResponse(
                {
                    "id": 1,
                    "ok": rc == 0,
                    "returncode": rc,
                    "stdout": "compiler stdout",
                    "stderr": "compiler stderr",
                },
                custody,
            )

    monkeypatch.setattr(
        module, "_batch_compile_server_client", lambda *a, **k: (Client(), None)
    )
    monkeypatch.setattr(
        module, "_shutdown_batch_compile_server", lambda **k: shutdown.append(True)
    )
    result = module._run_batch_compile_build(
        execution_context=_native_context(module),
        env=environment,
        file_path="fixture.py",
        output_root=tmp_path,
        output_binary=tmp_path / "fixture",
        build_profile="dev",
        target_python=_parse_target_python_version("3.15"),
        no_cache=False,
        rebuild=False,
        request_timeout=2.0,
        budget=module.compat_backends.ItemBudget(
            module.compat_backends.TimeoutPolicy.from_environment({}), None
        ),
    )
    matched = case in {"server", "descendant"}
    assert result.rss_limit_exceeded is matched
    assert result.returncode == (
        137
        if matched
        else 124
        if case == "timeout"
        else 0
        if case == "success"
        else module.memory_guard.INFRASTRUCTURE_RETURN_CODE
        if case == "malformed" and protocol_death
        else 127
        if protocol_death
        else 1
    )
    assert requests == ["build"]
    assert submitted_environments == [environment]
    assert shutdown == (
        [True] if case == "timeout" or protocol_death and case != "success" else []
    )
    if case != "success":
        assert result.build_failed
    assert result.timed_out is (case == "timeout")
    # Uncertain batch ownership must not erase the failing suite verdict.
    suite = module._memory_guard_trip_outcome()
    assert suite is not None and suite.returncode != 0
    assert suite.rss_limit_exceeded is (case != "malformed")


def test_batch_admission_preserves_prior_suite_trip_without_launch(
    monkeypatch, tmp_path
):
    module = _load_diff_module()
    marker = tmp_path / "trip.json"
    module.harness_outcomes.publish_suite_trip(marker, _suite_trip_entry())
    monkeypatch.setattr(module, "_diff_memory_guard_trip_file", lambda: marker)
    monkeypatch.setenv(module._DIFF_MEMORY_GUARD_TRIP_FILE_ENV, str(marker))

    def forbidden(*args, **kwargs):
        raise AssertionError("suite trip must stop a new batch request")

    monkeypatch.setattr(module, "_batch_compile_server_client", forbidden)
    result = module._run_batch_compile_build(
        execution_context=_native_context(module),
        env={module._DIFF_MEMORY_GUARD_TRIP_FILE_ENV: str(marker)},
        file_path="fixture.py",
        output_root=tmp_path,
        output_binary=tmp_path / "fixture",
        build_profile="dev",
        target_python=_parse_target_python_version("3.15"),
        no_cache=False,
        rebuild=False,
        request_timeout=2.0,
        budget=module.compat_backends.ItemBudget(
            module.compat_backends.TimeoutPolicy.from_environment({}), None
        ),
    )
    assert result.rss_limit_exceeded and result.build_failed
    assert result.child_returncode is None


def test_sentinel_publishes_live_request_ancestry_before_termination(
    monkeypatch, tmp_path
):
    module = _load_diff_module()
    guard = module.harness_memory_guard
    sample = module.memory_guard.ProcessSample
    samples = {
        100: sample(100, 1, 1, "suite", pgid=100, started_at_ns=900),
        11: sample(11, 100, 1, "batch", pgid=11, started_at_ns=1000),
        22: sample(22, 11, 5 * 1024 * 1024, "compiler", pgid=22, started_at_ns=2000),
    }
    victim = samples[22]
    marker = tmp_path / "trip.json"
    monkeypatch.delenv("MOLT_BACKEND_DAEMON_SUITE_LEASE", raising=False)
    monkeypatch.setattr(
        module.memory_guard, "sample_processes_custody", lambda _interest: samples
    )
    install_thread_module_view(
        monkeypatch,
        "time",
        time,
        guard,
        monotonic_ns=lambda: 110,
    )
    monkeypatch.setattr(guard, "_claim_terminated_pgid", lambda pgid: True)
    monkeypatch.setattr(
        guard.process_sentinel,
        "process_groups",
        lambda *a, **k: [guard.process_sentinel.ProcessGroup(22, (victim,), True)],
    )

    def publish(_violation, _resolved, payload):
        entry = _suite_trip_entry(22, 2000)
        entry["shared_sentinel_event"] = dict(payload)
        module.harness_outcomes.publish_suite_trip(marker, entry)

    def terminate(*args, **kwargs):
        assert marker.exists()
        samples.clear()

    monkeypatch.setattr(guard.process_sentinel, "terminate_group", terminate)
    sentinel = guard.repo_process_sentinel(
        repo_root=tmp_path,
        artifact_root=tmp_path,
        label="request_fixture",
        limits=guard.HarnessMemoryLimits(
            enabled=True,
            max_process_rss_gb=10,
            max_total_rss_gb=10,
            max_global_rss_gb=4,
            poll_interval=0.01,
        ),
        drain_on_exit=False,
        on_violation=publish,
    )
    sentinel._tree_tracker = module.memory_guard.ProcessTreeTracker(100)
    monkeypatch.setattr(
        sentinel,
        "_record_skipped_protected_groups",
        lambda samples, *, within_pids: None,
    )
    sentinel.scan_once()
    assert not samples
    evidence = module.harness_outcomes.read_suite_trip({}, path=marker)
    assert evidence.infrastructure_failure is None
    child = module.memory_guard.GuardedChildProcess(
        11, 11, 11, ("batch",), "fixture", 1000
    )
    assert evidence.trips[0].matches(child, (), request_started_at_ns=100)
    assert not evidence.trips[0].matches(child, (), request_started_at_ns=120)


def _suite_trip_entry(pid=11, born=1000):
    return {
        "event": "guard_tripped",
        "message": "observed RSS trip",
        "violation": {"rss_kb": 4096, "scope": "process_tree"},
        "shared_sentinel_event": {
            "event": "repo_process_guard_tripped",
            "victim_pgid": pid,
            "termination_claimed_at_ns": 120,
            "violation": {
                "pgid": pid,
                "process_samples": [{"pid": pid, "started_at_ns": born}],
            },
            "termination": {"rss_triggered": True, "attempted": True},
        },
    }


@pytest.mark.parametrize("selected_has_marker", [False, True])
def test_suite_trip_uses_only_supplied_environment(
    tmp_path, monkeypatch, selected_has_marker
):
    module = _load_diff_module()
    ambient = tmp_path / "ambient.json"
    ambient.write_text("invalid ambient evidence", encoding="utf-8")
    selected = tmp_path / "selected.json"
    module.harness_outcomes.publish_suite_trip(selected, _suite_trip_entry())
    monkeypatch.setenv(module._DIFF_MEMORY_GUARD_TRIP_FILE_ENV, str(ambient))

    def forbidden():
        pytest.fail("suite evidence read invented a default artifact location")

    monkeypatch.setattr(module, "_diff_memory_guard_trip_file", forbidden)
    environment = (
        {module._DIFF_MEMORY_GUARD_TRIP_FILE_ENV: str(selected)}
        if selected_has_marker
        else {}
    )
    actual = module._memory_guard_trip_outcome(environment=environment)
    if selected_has_marker:
        assert actual.rss_limit_exceeded
        assert actual.infrastructure_failure is None
    else:
        assert actual is None
    assert module._memory_guard_trip_outcome().infrastructure_failure is not None


@pytest.mark.parametrize(
    "record", ["valid", "missing_rss", "missing_claim", "early_claim"]
)
def test_suite_trip_requires_recorded_rss_and_identity_evidence(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    record: Literal["valid", "missing_rss", "missing_claim", "early_claim"],
) -> None:
    import json

    module = _load_diff_module()
    marker = tmp_path / "trip.json"
    monkeypatch.setattr(module, "_diff_memory_guard_trip_file", lambda: marker)
    monkeypatch.setenv(module._DIFF_MEMORY_GUARD_TRIP_FILE_ENV, str(marker))
    assert module._memory_guard_trip_outcome() is None
    entry = _suite_trip_entry()
    event = entry["shared_sentinel_event"]
    if record == "missing_rss":
        entry["violation"] = None
    elif record == "missing_claim":
        del event["termination_claimed_at_ns"]
    elif record == "early_claim":
        event["observed_at_ns"] = event["termination_claimed_at_ns"] + 1
    payload = {"event": "guard_tripped", "trips": [entry]}
    marker.write_text(json.dumps(payload), encoding="utf-8")
    result = module._memory_guard_trip_outcome()
    assert result is not None
    valid = record == "valid"
    assert result.rss_limit_exceeded is valid
    assert (result.infrastructure_failure is None) is valid
    assert result.resource_failure == ("rss_limit_exceeded" if valid else None)
    assert module._memory_guard_trip_outcome() is not None


@pytest.mark.parametrize("failure_kind", ["callback", "publication"])
def test_sentinel_failure_reaches_parent_without_trip_file(
    tmp_path, monkeypatch, failure_kind
):
    from molt import file_publication

    module = _load_diff_module()
    marker = tmp_path / "trip.json"
    monkeypatch.setattr(module, "_diff_memory_guard_trip_file", lambda: marker)
    monkeypatch.setenv(module._DIFF_MEMORY_GUARD_TRIP_FILE_ENV, str(marker))

    def fail_callback(*args):
        if failure_kind == "publication":
            module._mark_memory_guard_tripped(_suite_trip_entry())
        raise OSError("callback fixture failed")

    if failure_kind == "publication":

        def fail_replace(*args):
            raise OSError("atomic marker publication failed")

        monkeypatch.setattr(file_publication, "durable_replace", fail_replace)
    sentinel = module.harness_memory_guard.repo_process_sentinel(
        repo_root=tmp_path,
        artifact_root=tmp_path,
        label="fixture",
        drain_on_exit=False,
        limits=module._diff_memory_guard_limits(),
        on_violation=fail_callback,
    )
    sentinel.tripped = True
    sentinel._notify_violation(None, None, {})
    result = module._memory_guard_trip_outcome(sentinel)
    assert not marker.exists()
    assert result.infrastructure_failure.phase == "rss_trip_evidence"
    assert result.resource_failure is None
    assert failure_kind in result.stderr


@pytest.mark.parametrize("publication_failed", [False, True])
def test_sentinel_retains_primary_and_stage_cleanup_failure(
    tmp_path, monkeypatch, publication_failed
):
    from molt import file_publication

    module = _load_diff_module()
    marker = tmp_path / "trip.json"
    stage = tmp_path / ".molt-fixture.tmp"
    monkeypatch.setattr(module, "_diff_memory_guard_trip_file", lambda: marker)
    monkeypatch.setenv(module._DIFF_MEMORY_GUARD_TRIP_FILE_ENV, str(marker))
    monkeypatch.setattr(
        file_publication,
        "staged_file_path",
        lambda destination, *, purpose="write": stage,
    )
    original_unlink = Path.unlink

    def publish(staged, destination):
        if publication_failed:
            raise OSError("primary marker publication failed")
        destination.write_bytes(staged.read_bytes())

    def fail_cleanup(path, *args, **kwargs):
        if path == stage:
            raise PermissionError("marker stage cleanup denied")
        return original_unlink(path, *args, **kwargs)

    monkeypatch.setattr(file_publication, "durable_replace", publish)
    monkeypatch.setattr(Path, "unlink", fail_cleanup)
    sentinel = module.harness_memory_guard.repo_process_sentinel(
        repo_root=tmp_path,
        artifact_root=tmp_path,
        label="fixture",
        drain_on_exit=False,
        limits=module._diff_memory_guard_limits(),
        on_violation=lambda *args: module._mark_memory_guard_tripped(
            _suite_trip_entry()
        ),
    )
    sentinel.tripped = True
    sentinel._notify_violation(None, None, {})
    result = module._memory_guard_trip_outcome(sentinel)
    assert marker.exists() is not publication_failed
    assert stage.exists()
    assert result.infrastructure_failure.phase == "rss_trip_evidence"
    assert result.resource_failure is None
    details = result.infrastructure_failure.details
    assert any("marker stage cleanup denied" in detail for detail in details)
    assert "marker stage cleanup denied" in result.stderr
    if publication_failed:
        assert "primary marker publication failed" in details[0]
        assert any(str(stage) in detail for detail in details[1:])
        assert "primary marker publication failed" in result.stderr


@pytest.mark.parametrize(
    "kind", ["rss", "allocator", "signal", "infrastructure", "timeout"]
)
def test_terminal_batch_result_survives_deadline_during_cleanup(
    tmp_path, monkeypatch, kind
):
    module = _load_diff_module()
    source = tmp_path / "fixture.py"
    source.write_text("print('guest')\n", encoding="utf-8")
    backends = module.compat_backends
    clock = SimpleNamespace(now=0.0)
    monkeypatch.setattr(backends, "time", SimpleNamespace(monotonic=lambda: clock.now))
    budget = backends.ItemBudget(backends.TimeoutPolicy.from_environment({}), 10.0)
    failure = module.memory_guard.GuardInfrastructureFailure(
        phase="temporary_artifact_custody", details=("batch cleanup failed",)
    )
    diagnostic = (
        "MemoryError: allocator exhausted"
        if kind == "allocator"
        else "preserved child diagnostic"
    )
    terminal = backends.BackendResult(
        None,
        diagnostic,
        {
            "rss": 125,
            "allocator": 137,
            "signal": 143,
            "infrastructure": 126,
            "timeout": 124,
        }[kind],
        build_failed=True,
        rss_limit_exceeded=kind == "rss",
        guard_signal=15 if kind == "signal" else None,
        infrastructure_failure=failure if kind == "infrastructure" else None,
        timed_out=kind == "timeout",
        detail="original terminal outcome",
        child_stderr=diagnostic,
        child_returncode=-9,
    )
    _install_native_layout(module, tmp_path, monkeypatch)
    monkeypatch.setattr(module, "_diff_measure_rss", lambda: False)
    monkeypatch.setattr(module, "_diff_fail_rss_kb", lambda: 0)
    monkeypatch.setattr(module, "_diff_batch_compile_server_enabled", lambda: True)
    monkeypatch.setattr(module, "_record_rss_metrics", lambda *a, **k: None)

    def batch(**kwargs):
        assert kwargs["budget"] is budget
        clock.now = 10.0
        return terminal

    monkeypatch.setattr(module, "_run_batch_compile_build", batch)
    actual = module._run_molt_owned(
        str(source),
        build_only=False,
        build_profile="dev",
        daemon_enabled=False,
        no_cache=False,
        rebuild=False,
        extra_env=None,
        execution_context=_native_context(module),
        output_root=tmp_path,
        environment={"MOLT_EXT_ROOT": str(tmp_path)},
        budget=budget,
    )
    if kind == "timeout":
        assert actual.detail.startswith(terminal.detail + "\n")
        assert str(source) in actual.detail
        assert replace(actual, detail=terminal.detail) == terminal
    else:
        assert actual == terminal
    assert actual.resource_failure == (
        "rss_limit_exceeded"
        if kind == "rss"
        else "allocation_failed"
        if kind == "allocator"
        else None
    )


@pytest.mark.parametrize("phase", ["build", "run"])
@pytest.mark.parametrize("source", ["guard", "metrics", "batch"])
def test_native_resource_evidence_survives_build_and_run(
    tmp_path, monkeypatch, phase, source
):
    module = _load_diff_module()
    _install_native_layout(module, tmp_path, monkeypatch)
    monkeypatch.setattr(module, "_diff_measure_rss", lambda: source == "metrics")
    monkeypatch.setattr(module, "_diff_fail_rss_kb", lambda: 1024)
    monkeypatch.setattr(
        module, "_diff_batch_compile_server_enabled", lambda: source == "batch"
    )
    selected = str(tmp_path / "context CLI python")
    monkeypatch.setattr(module, "_record_rss_metrics", lambda *a, **k: None)
    monkeypatch.setattr(
        module,
        "_parse_time_metrics",
        lambda path: {
            "max_rss": 2048 if path.name == phase + ".time" else 1,
        },
    )

    def result(active_phase):
        exhausted = active_phase == phase
        return module.harness_memory_guard.GuardedCompletedProcess(
            ["fixture"],
            125 if exhausted and source != "metrics" else 0,
            "partial stdout",
            "child diagnostic",
            elapsed_s=0.1,
            child_returncode=-9 if exhausted and source != "metrics" else 0,
            violation=module.memory_guard.RssViolation(7, 2048, "fixture")
            if exhausted and source != "metrics"
            else None,
            child_stderr="child diagnostic",
        )

    monkeypatch.setattr(
        module,
        "_run_batch_compile_build",
        lambda **k: module.compat_backends.BackendResult.from_process(result("build")),
    )

    def run(
        command: list[str],
        *,
        env: Mapping[str, str],
        timeout: float | None,
        time_path: Path | None,
        deadline_clock: Callable[[], float] | None,
    ) -> harness_memory_guard.GuardedCompletedProcess:
        active_phase = "build" if "molt.cli" in command else "run"
        if active_phase == "build":
            assert command[0] == selected
        return result(active_phase)

    monkeypatch.setattr(module, "_run_with_optional_time", run)
    context = module.compat_backends.BackendExecutionContext(
        molt_cli_python=selected,
        target_python=_parse_target_python_version("3.12"),
        build_profile="dev",
        capabilities="",
        environment={"MOLT_EXT_ROOT": str(tmp_path)},
        budget=module.compat_backends.ItemBudget(
            module.compat_backends.TimeoutPolicy.from_environment({}), None
        ),
    )
    actual = module._run_molt_owned(
        "fixture.py",
        build_only=False,
        build_profile="dev",
        daemon_enabled=False,
        no_cache=False,
        rebuild=False,
        extra_env=None,
        execution_context=context,
        output_root=tmp_path,
        environment={"MOLT_EXT_ROOT": str(tmp_path)},
        budget=module.compat_backends.ItemBudget(
            module.compat_backends.TimeoutPolicy.from_environment({}), None
        ),
    )
    assert actual.rss_limit_exceeded and actual.resource_failure == "rss_limit_exceeded"
    assert actual.build_failed is (phase == "build")
    assert actual.child_stderr == "child diagnostic"
    assert actual.child_returncode == (0 if source == "metrics" else -9)
    assert "partial stdout" in (actual.stderr if phase == "build" else actual.stdout)


@pytest.mark.parametrize("phase", ["build", "run"])
def test_native_timeout_preserves_guard_outcome_and_raw_streams(
    tmp_path, monkeypatch, phase
):
    module = _load_diff_module()
    source = tmp_path / "fixture.py"
    source.write_text("print('guest')\n", encoding="utf-8")
    _install_native_layout(module, tmp_path, monkeypatch)
    monkeypatch.setattr(module, "_diff_measure_rss", lambda: False)
    monkeypatch.setattr(module, "_diff_batch_compile_server_enabled", lambda: False)
    monkeypatch.setattr(
        module, "_memory_guard_trip_outcome", lambda *, environment=None: None
    )
    monkeypatch.setattr(module, "_diff_root", lambda: tmp_path)
    monkeypatch.setattr(module, "_diff_memory_guard_limits", lambda *_: None)
    monkeypatch.setattr(module, "_diff_memory_guard_trip_file", lambda: None)
    metrics = []
    monkeypatch.setattr(
        module, "_record_rss_metrics", lambda *a, **k: metrics.append(k)
    )
    calls = []

    def launch(command, **kwargs):
        calls.append(command)
        assert kwargs["text"] is False
        if "molt.cli" in command:
            # The unset local policy gets the scheduled native allowance.
            from tools.nightly_sharding import SHARD_ITEM_TIMEOUTS_S

            scheduled = SHARD_ITEM_TIMEOUTS_S["differential"]
            assert scheduled is not None
            assert kwargs["timeout"] == 2 * scheduled
        else:
            assert kwargs["timeout"] is None
        timed_out = ("molt.cli" in command) == (phase == "build")
        return module.harness_memory_guard.GuardedCompletedProcess(
            command,
            124 if timed_out else 0,
            b"partial stdout\r\n\xff",
            b"guest\r\n\xfe\nmemory_guard: timeout" if timed_out else b"",
            child_stderr=b"guest\r\n\xfe" if timed_out else b"",
            elapsed_s=5.1,
            child_returncode=-9 if timed_out else 0,
            timed_out=timed_out,
            guard_signal=9 if timed_out else None,
        )

    monkeypatch.setattr(
        module.harness_memory_guard.HarnessExecutionContext,
        "from_env",
        lambda *a, **k: SimpleNamespace(run=launch),
    )
    actual = module._run_molt_owned(
        str(source),
        build_only=False,
        build_profile="dev",
        daemon_enabled=False,
        no_cache=False,
        rebuild=False,
        extra_env=None,
        execution_context=_native_context(module),
        output_root=tmp_path,
        environment={"MOLT_EXT_ROOT": str(tmp_path)},
        budget=module.compat_backends.ItemBudget(
            module.compat_backends.TimeoutPolicy.from_environment({}), None
        ),
    )
    assert actual.timed_out and actual.returncode == 124
    assert actual.child_returncode == -9 and actual.guard_signal == 9
    assert actual.build_failed is (phase == "build")
    if phase == "build":
        assert (
            "build timed out after " in actual.detail and str(source) in actual.detail
        )
    assert (
        actual.child_stderr.encode("utf-8", errors="surrogateescape")
        == b"guest\r\n\xfe"
    )
    assert "memory_guard: timeout" in actual.stderr
    assert actual.resource_failure is None
    assert metrics[-1]["status"] == phase + "_timeout"
    assert len(calls) == (1 if phase == "build" else 2)


@pytest.mark.skipif(os.name != "posix", reason="POSIX operator signal delivery")
@pytest.mark.parametrize("signal_name", ("SIGINT", "SIGTERM"))
def test_operator_signal_closes_real_child_before_returning_typed_outcome(
    tmp_path, monkeypatch, signal_name
):
    import signal

    module = _load_diff_module()
    _configure_guard(
        module, monkeypatch, tmp_path, process_gb=0.5, tree_gb=1.0, global_gb=2.0
    )
    completed = []
    original_run = module.harness_memory_guard.HarnessExecutionContext.run

    def retain(self, *args, **kwargs):
        result = original_run(self, *args, **kwargs)
        completed.append(result)
        return result

    monkeypatch.setattr(
        module.harness_memory_guard.HarnessExecutionContext, "run", retain
    )
    previous = signal.getsignal(getattr(signal, signal_name))
    result = module._run_subprocess(
        [
            sys.executable,
            "-B",
            "-c",
            "import os,signal,sys; print(os.getpid(),flush=True); "
            "os.kill(int(sys.argv[1]),getattr(signal,sys.argv[2]))\n"
            + HUNG_CHILD_SOURCE,
            str(os.getpid()),
            signal_name,
        ],
        env=os.environ.copy(),
        timeout=5,
    )
    assert result.guard_signal == getattr(signal, signal_name)
    assert result.resource_failure is None and not result.timed_out
    assert result.infrastructure_failure is None
    assert len(completed) == 1 and completed[0].descendants_closed
    assert signal.getsignal(getattr(signal, signal_name)) is previous
    child_pid = int(result.stdout.strip())
    assert not process_model.pid_alive(child_pid)


def test_native_build_runs_inside_the_frontend_image_and_the_guest_does_not(
    tmp_path, monkeypatch
):
    """HF-726: the compiler child takes the image; the compiled program never."""
    from molt.uv_environment import bytecode_prefix as environment_bytecode_prefix

    module = _load_diff_module()
    _install_native_layout(module, tmp_path, monkeypatch)
    monkeypatch.setattr(module, "_diff_measure_rss", lambda: False)
    monkeypatch.setattr(module, "_diff_fail_rss_kb", lambda: 0)
    monkeypatch.setattr(module, "_diff_batch_compile_server_enabled", lambda: False)
    monkeypatch.setattr(module, "_record_rss_metrics", lambda *a, **k: None)
    image = tmp_path / "image"
    harness = {
        "MOLT_EXT_ROOT": str(tmp_path),
        "UV_PROJECT_ENVIRONMENT": str(tmp_path / "harness"),
        "PYTHONPYCACHEPREFIX": str(tmp_path / "harness" / "bytecode"),
    }
    seen = {}

    def run(
        command: list[str],
        *,
        env: Mapping[str, str],
        timeout: float | None,
        time_path: Path | None,
        deadline_clock: Callable[[], float] | None,
    ) -> harness_memory_guard.GuardedCompletedProcess:
        phase = "build" if "molt.cli" in command else "run"
        seen[phase] = dict(env)
        if phase == "build":
            output = Path(command[command.index("--output") + 1])
            output.parent.mkdir(parents=True, exist_ok=True)
            output.write_bytes(b"")
        return module.harness_memory_guard.GuardedCompletedProcess(
            list(command), 0, "", "", elapsed_s=0.1, child_stderr=""
        )

    monkeypatch.setattr(module, "_run_with_optional_time", run)
    context = module.compat_backends.BackendExecutionContext(
        molt_cli_python=str(image / "bin" / "python"),
        target_python=_parse_target_python_version("3.13"),
        build_profile="dev",
        capabilities="",
        environment=harness,
        budget=module.compat_backends.ItemBudget(
            module.compat_backends.TimeoutPolicy.from_environment({}), None
        ),
        compiler_environment_root=image,
    )
    module._run_molt_owned(
        "fixture.py",
        build_only=False,
        build_profile="dev",
        daemon_enabled=False,
        no_cache=False,
        rebuild=False,
        extra_env=None,
        execution_context=context,
        output_root=tmp_path,
        environment=harness,
        budget=context.budget,
    )
    assert seen["build"]["UV_PROJECT_ENVIRONMENT"] == str(image)
    assert seen["build"]["PYTHONPYCACHEPREFIX"] == str(
        environment_bytecode_prefix(image)
    )
    assert seen["run"]["UV_PROJECT_ENVIRONMENT"] == harness["UV_PROJECT_ENVIRONMENT"]
    assert seen["run"]["PYTHONPYCACHEPREFIX"] == harness["PYTHONPYCACHEPREFIX"]

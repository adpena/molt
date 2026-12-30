from __future__ import annotations

from tests.wasm_execution_manifest import wasm_execution_launch

import contextlib
from collections.abc import Callable, Mapping
import atexit

from molt._wasm_abi_generated import WASM_EXECUTION_MANIFEST_VERSION

import json
import os
import subprocess
import sys
import time
from pathlib import Path
from typing import Literal
from molt.checkout_state import scratch_state_root
import platform

import molt.dx as molt_dx
import pytest

from tests.process_guard_common import install_module_view, run_guarded_test_process
from tests.tools.perf_scoreboard_fixtures import (
    benchmark_oracle_interpreter,
    benchmark_oracle_metadata,
)
from tools import bench as bench_tool

pytestmark = pytest.mark.usefixtures("host_syntax_facts")


REPO_ROOT = Path(__file__).resolve().parents[1]


@pytest.fixture(autouse=True)
def unit_benchmark_reference(monkeypatch: pytest.MonkeyPatch) -> None:
    # These boundary tests mock sampling/building; live managed admission is
    # exercised in test_python_interpreter rather than repeated per fixture.
    monkeypatch.setattr(
        bench_tool,
        "_select_cpython_reference",
        lambda: benchmark_oracle_interpreter(sys.executable),
    )


def test_isolated_reference_preserves_declared_imports_argv_data_and_cwd(
    tmp_path: Path,
) -> None:
    from tools.bench_evidence import benchmark_reference_invocation

    project = tmp_path / "project"
    hostile = tmp_path / "hostile"
    project.mkdir()
    hostile.mkdir()
    marker = tmp_path / "startup-ran"
    (hostile / "sitecustomize.py").write_text(
        f"from pathlib import Path; Path({str(marker)!r}).touch()\n", encoding="utf-8"
    )
    (project / "dependency.py").write_text("VALUE = 'declared'\n", encoding="utf-8")
    (project / "input.txt").write_text("payload", encoding="utf-8")
    script = project / "driver.py"
    script.write_text(
        "import json, sys\nfrom pathlib import Path\nfrom dependency import VALUE\n"
        "print(json.dumps([VALUE, sys.argv[1], Path('input.txt').read_text(), "
        "str(Path.cwd()), sys.flags.isolated, sys.flags.no_site, sys.dont_write_bytecode]))\n",
        encoding="utf-8",
    )
    invocation = benchmark_reference_invocation(
        (sys.executable,),
        script,
        {
            **os.environ,
            "PYTHONHOME": str(hostile),
            "PYTHONPATH": str(hostile),
            "PYTHONHASHSEED": "123",
            "__PYVENV_LAUNCHER__": str(hostile / "python"),
        },
        run_args=("argument",),
        import_roots=(project,),
        cwd=project,
    )
    outputs = [
        run_guarded_test_process(
            invocation.command,
            env=invocation.environment,
            cwd=invocation.cwd,
            timeout=20,
            check=True,
        )
        for _ in range(2)
    ]
    assert outputs[0].stdout == outputs[1].stdout
    assert json.loads(outputs[0].stdout) == [
        "declared",
        "argument",
        "payload",
        str(project),
        1,
        1,
        True,
    ]
    assert not marker.exists()
    assert not list(project.rglob("*.pyc"))
    assert not any(name.startswith("PYTHON") for name in invocation.environment)
    assert "__PYVENV_LAUNCHER__" not in invocation.environment


def test_admitted_isolated_reference_imports_a_sibling_from_another_cwd(
    tmp_path: Path,
) -> None:
    from tools.bench_evidence import admit_benchmark_workload

    project = tmp_path / "project"
    project.mkdir()
    script = project / "driver.py"
    script.write_text("from sibling import VALUE\nprint(VALUE)\n", encoding="utf-8")
    (project / "sibling.py").write_text("VALUE = 42\n", encoding="utf-8")
    with admit_benchmark_workload(
        script,
        project_root=project,
        run_args=[],
        molt_args=[],
    ) as workload:
        invocation = workload.reference_invocation((sys.executable,), os.environ)
        result = run_guarded_test_process(
            invocation.command,
            env=invocation.environment,
            cwd=tmp_path,
            timeout=20,
            check=True,
        )
    assert result.stdout == "42\n" and not result.stderr


def _guarded_result(args, returncode, stdout, stderr):
    """A closed typed guard observation for boundary-specific fault injection."""
    return bench_tool.harness_memory_guard.GuardedCompletedProcess(
        args,
        returncode,
        stdout,
        stderr,
        elapsed_s=0.01,
        child_elapsed_s=0.01,
        child_returncode=returncode,
        child_stderr=stderr,
        descendants_closed=True,
        peak=bench_tool.memory_guard.RssViolation(
            pid=123, rss_kb=1024, command="probe", scope="process"
        ),
    )


@contextlib.contextmanager
def _admitted_workloads(scripts):
    from tools.bench_evidence import admit_benchmark_workload

    with contextlib.ExitStack() as custody:
        yield {
            script: custody.enter_context(
                admit_benchmark_workload(
                    Path(script),
                    project_root=REPO_ROOT,
                    run_args=bench_tool.resolve_benchmark_run_args(script),
                    molt_args=bench_tool.molt_args_for_benchmark(script),
                )
            )
            for script in scripts
        }


def test_molt_build_cmd_supports_explicit_profile() -> None:
    assert bench_tool._molt_build_cmd("release") == [
        sys.executable,
        "-m",
        "molt.cli",
        "build",
        "--build-profile",
        "release",
    ]


@pytest.fixture
def scratch_bench_checkout(monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> Path:
    """Point the bench at a scratch checkout.

    `_canonical_bench_env` creates every root of the environment it resolves.
    A base environment without a hosted job's custody contract resolves a CI
    clone as its own artifact and toolchain root, so with the real checkout
    the bench would create ``target/`` or ``target-root/`` there (HF-F108).
    """
    checkout = tmp_path / "checkout"
    checkout.mkdir()
    monkeypatch.setattr(bench_tool, "REPO_ROOT", checkout)
    monkeypatch.setattr(bench_tool, "BENCH_RESULTS_DIR", checkout / "bench" / "results")
    return checkout


@pytest.mark.usefixtures("scratch_bench_checkout")
def test_canonical_bench_env_preserves_explicit_roots_and_session(
    tmp_path: Path,
) -> None:
    artifact_root = tmp_path / "artifacts"
    env = bench_tool._canonical_bench_env(
        {
            "MOLT_EXT_ROOT": str(artifact_root),
            "MOLT_SESSION_ID": "bench-review",
        }
    )

    selected_root = artifact_root.resolve()
    assert env["MOLT_EXT_ROOT"] == str(selected_root)
    assert env["CARGO_TARGET_DIR"] == str(
        molt_dx.cargo_target_dir_for_artifact_root(
            selected_root, env["MOLT_SESSION_ID"], source_root=bench_tool.REPO_ROOT
        )
    )
    assert env["MOLT_CACHE"] == str(selected_root / ".molt_cache")
    assert env["MOLT_DIFF_ROOT"] == str(
        scratch_state_root(
            selected_root / "tmp", owner=bench_tool.REPO_ROOT, create=False
        )
        / "diff"
    )
    assert env["TMPDIR"] == str(
        scratch_state_root(
            selected_root / "tmp", owner=bench_tool.REPO_ROOT, create=False
        )
    )
    assert env["MOLT_BENCH_TMP_ROOT"] == str(
        scratch_state_root(
            selected_root / "tmp", owner=bench_tool.REPO_ROOT, create=False
        )
        / "bench"
    )
    assert env["PYTHONPATH"] == str(bench_tool.REPO_ROOT / "src")
    assert env["MOLT_SESSION_ID"] == "bench-review"


@pytest.mark.usefixtures("scratch_bench_checkout")
def test_canonical_bench_env_preserves_independent_explicit_artifact_env(
    tmp_path: Path,
) -> None:
    explicit = {
        "MOLT_EXT_ROOT": str(tmp_path / "ext-root"),
        "CARGO_TARGET_DIR": str(tmp_path / "cargo-target"),
        "MOLT_DIFF_CARGO_TARGET_DIR": str(tmp_path / "diff-cargo-target"),
        "MOLT_CACHE": str(tmp_path / "cache-root"),
        "MOLT_DIFF_ROOT": str(tmp_path / "diff-root"),
        "MOLT_DIFF_TMPDIR": str(tmp_path / "diff-tmp"),
        "UV_CACHE_DIR": str(tmp_path / "uv-cache"),
        "TMPDIR": str(tmp_path / "tmp-root"),
        "CARGO_INCREMENTAL": "1",
        "MOLT_SESSION_ID": "caller-session",
    }

    env = bench_tool._canonical_bench_env(explicit)

    for key, value in explicit.items():
        assert env[key] == value
    assert env["MOLT_BENCH_TMP_ROOT"] == str(tmp_path / "diff-tmp" / "bench")
    conformance_defaults = bench_tool.build_molt_conformance_env(
        bench_tool.REPO_ROOT,
        "caller-session",
        {},
    )
    for key, value in explicit.items():
        if key in conformance_defaults and key not in {
            "CARGO_INCREMENTAL",
            "MOLT_SESSION_ID",
        }:
            assert env[key] != conformance_defaults[key]
    assert env["PYTHONPATH"] == str(bench_tool.REPO_ROOT / "src")


def test_canonical_bench_env_empty_base_ignores_ambient_artifact_env(
    monkeypatch,
    tmp_path: Path,
    scratch_bench_checkout: Path,
) -> None:
    checkout = scratch_bench_checkout
    ambient_root = tmp_path / "ambient-root"
    monkeypatch.setenv("MOLT_EXT_ROOT", str(ambient_root))
    monkeypatch.setenv("CARGO_TARGET_DIR", str(ambient_root / "target"))

    env = bench_tool._canonical_bench_env({})

    # The checkout is its own artifact root, and the generated bench session
    # does not scope its target.
    assert env["MOLT_EXT_ROOT"] == str(checkout.resolve())
    assert env["CARGO_TARGET_DIR"] == str(checkout.resolve() / "target")
    assert not ambient_root.exists()


def test_prepare_molt_binary_defaults_to_cache_reuse(
    monkeypatch, tmp_path: Path
) -> None:
    script = tmp_path / "bench_sample.py"
    script.write_text("print(1)\n", encoding="utf-8")
    commands: list[list[str]] = []
    pruned_envs: list[dict[str, str]] = []

    def fake_guard(command, **kwargs):
        del kwargs
        commands.append(list(command))
        out_dir = Path(command[command.index("--out-dir") + 1])
        output = out_dir / "bench_sample_molt"
        output.write_bytes(b"binary")
        return subprocess.CompletedProcess(
            command,
            0,
            json.dumps({"data": {"output": str(output)}}),
            "",
        )

    monkeypatch.setattr(
        bench_tool,
        "_canonical_bench_env",
        lambda env: {"BASE": "1", "MOLT_EXT_ROOT": str(tmp_path)},
    )
    monkeypatch.setattr(
        bench_tool,
        "_prune_backend_daemons",
        lambda env=None: pruned_envs.append(dict(env or {})),
    )
    monkeypatch.setattr(
        bench_tool.harness_memory_guard,
        "guarded_completed_process",
        fake_guard,
    )

    binary = bench_tool.prepare_molt_binary(str(script), env={})

    assert isinstance(binary, bench_tool.MoltBinary)
    try:
        command = commands[0]
        assert "--cache" in command
        assert "--rebuild" not in command
        assert pruned_envs == [
            {
                "BASE": "1",
                "MOLT_EXT_ROOT": str(tmp_path),
                "MOLT_PROJECT_ROOT": str(bench_tool.REPO_ROOT.resolve()),
            }
        ]
    finally:
        binary.temp_dir.cleanup()


def test_prepare_molt_binary_can_force_cold_rebuild(
    monkeypatch, tmp_path: Path
) -> None:
    script = tmp_path / "bench_sample.py"
    script.write_text("print(1)\n", encoding="utf-8")
    commands: list[list[str]] = []

    def fake_guard(command, **kwargs):
        del kwargs
        commands.append(list(command))
        out_dir = Path(command[command.index("--out-dir") + 1])
        output = out_dir / "bench_sample_molt"
        output.write_bytes(b"binary")
        return subprocess.CompletedProcess(
            command,
            0,
            json.dumps({"data": {"output": str(output)}}),
            "",
        )

    monkeypatch.setattr(
        bench_tool,
        "_canonical_bench_env",
        lambda env: {"BASE": "1", "MOLT_EXT_ROOT": str(tmp_path)},
    )
    monkeypatch.setattr(bench_tool, "_prune_backend_daemons", lambda env=None: None)
    monkeypatch.setattr(
        bench_tool.harness_memory_guard,
        "guarded_completed_process",
        fake_guard,
    )

    binary = bench_tool.prepare_molt_binary(
        str(script),
        env={},
        use_molt_build_cache=False,
    )

    assert isinstance(binary, bench_tool.MoltBinary)
    try:
        command = commands[0]
        assert "--rebuild" in command
        assert "--cache" not in command
    finally:
        binary.temp_dir.cleanup()


def test_bench_run_cmd_uses_memory_guard_by_default(monkeypatch) -> None:
    calls: list[dict[str, object]] = []

    def fake_guard(command, **kwargs):
        calls.append({"command": command, **kwargs})
        return subprocess.CompletedProcess(command, 0, "out", "err")

    monkeypatch.setattr(
        bench_tool.harness_memory_guard,
        "guarded_completed_process",
        fake_guard,
    )

    result = bench_tool._run_cmd(["tool", "arg"], env={}, capture=True, tty=False)

    assert result == bench_tool._RunResult(0, "out", "err")
    assert calls[0]["command"] == ["tool", "arg"]
    assert calls[0]["prefix"] == "MOLT_BENCH"


def test_bench_run_cmd_routes_tty_through_guard_without_raw_pty(monkeypatch) -> None:
    limits = bench_tool.harness_memory_guard.HarnessMemoryLimits(
        enabled=False,
        max_process_rss_gb=1.0,
        max_total_rss_gb=1.0,
        max_global_rss_gb=1.0,
        poll_interval=0.1,
    )
    calls: list[dict[str, object]] = []

    def fake_guard(command, **kwargs):
        calls.append({"command": command, **kwargs})
        return subprocess.CompletedProcess(command, 0, None, None)

    monkeypatch.setattr(
        bench_tool.harness_memory_guard,
        "guarded_completed_process",
        fake_guard,
    )

    result = bench_tool._run_cmd(
        ["tool", "arg"], env={}, capture=False, tty=True, limits=limits
    )

    assert result == bench_tool._RunResult(0, "", "")
    assert calls[0]["command"] == ["tool", "arg"]
    assert calls[0]["capture_output"] is False
    assert calls[0]["limits"] is limits


def test_bench_run_cmd_preserves_guard_infrastructure_metadata(monkeypatch) -> None:
    failure = bench_tool.memory_guard.GuardInfrastructureFailure(
        phase="temporary_artifact_custody",
        details=("scratch receipt retention failed",),
    )
    completed = subprocess.CompletedProcess(["tool"], 125, "out", "err")
    completed.child_returncode = 0
    completed.infrastructure_failure = failure
    monkeypatch.setattr(
        bench_tool.harness_memory_guard,
        "guarded_completed_process",
        lambda *_args, **_kwargs: completed,
    )

    result = bench_tool._run_cmd(["tool"], env={}, capture=True, tty=False)

    assert result.returncode == 125
    assert result.child_returncode == 0
    assert result.infrastructure_failure is failure


def test_prepare_molt_binary_classifies_infrastructure_without_retry(
    monkeypatch, tmp_path: Path
) -> None:
    script = tmp_path / "bench_sample.py"
    script.write_text("print(1)\n", encoding="utf-8")
    infrastructure_failure = bench_tool.memory_guard.GuardInfrastructureFailure(
        phase="temporary_artifact_custody",
        details=("scratch receipt retention failed",),
    )
    calls = 0

    def fake_guard(command, **_kwargs):
        nonlocal calls
        calls += 1
        completed = subprocess.CompletedProcess(
            command, 125, "child ok", "guard failed"
        )
        completed.child_returncode = 0
        completed.infrastructure_failure = infrastructure_failure
        completed.timed_out = False
        completed.violation = None
        completed.orphaned_process_groups = ()
        return completed

    monkeypatch.setattr(
        bench_tool, "_canonical_bench_env", lambda env: {"MOLT_EXT_ROOT": str(tmp_path)}
    )
    monkeypatch.setattr(bench_tool, "_prune_backend_daemons", lambda env=None: None)
    monkeypatch.setattr(
        bench_tool.harness_memory_guard, "guarded_completed_process", fake_guard
    )

    failure = bench_tool.prepare_molt_binary(str(script), env={})

    assert isinstance(failure, bench_tool.MoltFailure)
    assert calls == 1
    assert failure.phase == "build"
    assert failure.status == "infrastructure_error"
    assert failure.returncode == 125
    assert failure.child_returncode == 0
    assert failure.infrastructure_failure is infrastructure_failure
    assert failure.signal is None
    assert bench_tool.molt_failure_payload(failure)["infrastructure_failure"] == {
        "phase": "temporary_artifact_custody",
        "details": ["scratch receipt retention failed"],
    }


@pytest.mark.parametrize("incident", ["rss", "orphaned"])
def test_prepare_molt_binary_does_not_retry_guard_incident_with_daemon_diagnostic(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    incident: Literal["rss", "orphaned"],
) -> None:
    script = tmp_path / "bench_sample.py"
    script.write_text("print(1)\n", encoding="utf-8")
    guard_violation = (
        bench_tool.memory_guard.RssViolation(
            pid=123, rss_kb=1024, command="molt build", scope="process"
        )
        if incident == "rss"
        else None
    )
    orphaned_groups = (123,) if incident == "orphaned" else ()
    diagnostic = "backend daemon returned empty response"
    attempts: list[Path] = []

    def build(
        command: list[str], **_kwargs: object
    ) -> bench_tool.harness_memory_guard.GuardedCompletedProcess[str]:
        out_dir = Path(command[command.index("--out-dir") + 1])
        (out_dir / "partial").write_bytes(b"incomplete build")
        attempts.append(out_dir)
        return bench_tool.harness_memory_guard.GuardedCompletedProcess(
            command,
            1,
            "",
            diagnostic,
            child_stderr=diagnostic,
            elapsed_s=0.01,
            violation=guard_violation,
            orphaned_process_groups=orphaned_groups,
            descendants_closed=True,
        )

    monkeypatch.setattr(
        bench_tool, "_canonical_bench_env", lambda env: {"MOLT_EXT_ROOT": str(tmp_path)}
    )
    monkeypatch.setattr(bench_tool, "_prune_backend_daemons", lambda env=None: None)
    monkeypatch.setattr(
        bench_tool.harness_memory_guard, "guarded_completed_process", build
    )
    install_module_view(
        monkeypatch, "time", time, bench_tool, sleep=lambda seconds: None
    )

    failure = bench_tool.prepare_molt_binary(str(script), env={})

    assert isinstance(failure, bench_tool.MoltFailure)
    assert len(attempts) == 1
    assert not attempts[0].exists()
    assert failure.detail == "backend_daemon_empty_response"
    assert failure.stderr == diagnostic
    assert failure.orphaned_process_groups == orphaned_groups
    if guard_violation is not None:
        assert failure.status == "rss_limit_exceeded"
        assert failure.guard_violation is not None
        assert failure.guard_violation["pid"] == guard_violation.pid


def test_measure_molt_run_classifies_infrastructure_as_non_evidence(
    monkeypatch, tmp_path: Path
) -> None:
    infrastructure_failure = bench_tool.memory_guard.GuardInfrastructureFailure(
        phase="temporary_artifact_custody",
        details=("scratch receipt retention failed",),
    )
    completed = _guarded_result(["molt-bin"], 125, "child ok", "guard failed")
    completed.child_returncode = 0
    completed.infrastructure_failure = infrastructure_failure
    completed.timed_out = False
    completed.violation = None
    completed.orphaned_process_groups = ()
    completed.elapsed_s = 0.125
    monkeypatch.setattr(
        bench_tool.harness_memory_guard,
        "guarded_completed_process",
        lambda *_args, **_kwargs: completed,
    )

    failure = bench_tool.measure_molt_run(tmp_path / "molt-bin")

    assert isinstance(failure, bench_tool.MoltFailure)
    assert failure.phase == "run"
    assert failure.status == "infrastructure_error"
    assert failure.returncode == 125
    assert failure.child_returncode == 0
    assert failure.infrastructure_failure is infrastructure_failure
    assert failure.signal is None


@pytest.mark.parametrize(
    (
        "returncode",
        "child_returncode",
        "timed_out",
        "has_infrastructure_failure",
        "expected_status",
    ),
    [
        (124, None, True, False, "timeout"),
        (124, 124, False, False, "runtime_failed"),
        (125, 0, False, True, "infrastructure_error"),
        (7, 7, False, True, "infrastructure_error"),
    ],
)
def test_measure_molt_run_exception_uses_typed_guard_outcome(
    monkeypatch,
    tmp_path: Path,
    returncode: int,
    child_returncode: int | None,
    timed_out: bool,
    has_infrastructure_failure: bool,
    expected_status: str,
) -> None:
    binary = tmp_path / "molt-bin"
    infrastructure_failure = (
        bench_tool.memory_guard.GuardInfrastructureFailure(
            phase="temporary_artifact_custody",
            details=("scratch receipt retention failed",),
        )
        if has_infrastructure_failure
        else None
    )
    guarded_result = _guarded_result(
        [str(binary)],
        returncode,
        "child stdout",
        "guard stderr",
    )
    guarded_result.child_returncode = child_returncode
    guarded_result.infrastructure_failure = infrastructure_failure
    guarded_result.timed_out = timed_out
    guarded_result.elapsed_s = 0.375
    guarded_result.violation = None
    guarded_result.orphaned_process_groups = ()
    timeout_error = subprocess.TimeoutExpired(
        [str(binary)],
        30.0,
        output="exception stdout",
        stderr="exception stderr",
    )
    timeout_error.guarded_result = guarded_result
    monkeypatch.setattr(
        bench_tool.harness_memory_guard,
        "guarded_completed_process",
        lambda *_args, **_kwargs: (_ for _ in ()).throw(timeout_error),
    )

    failure = bench_tool.measure_molt_run(binary, label="typed outcome")

    assert isinstance(failure, bench_tool.MoltFailure)
    assert failure.status == expected_status
    assert failure.returncode == returncode
    assert failure.child_returncode == child_returncode
    assert failure.timed_out is timed_out
    assert failure.elapsed_s == 0.375
    assert failure.stdout == "child stdout"
    assert failure.stderr == "guard stderr"
    assert failure.infrastructure_failure is infrastructure_failure
    assert failure.signal is None


def test_measure_runtime_uses_guard_child_elapsed(monkeypatch) -> None:
    completed = _guarded_result(["tool"], 0, "out", "")
    completed.elapsed_s = 9.0125
    completed.child_elapsed_s = 0.0125
    limits = bench_tool.harness_memory_guard.limits_from_env("MOLT_BENCH", {})
    calls: list[dict[str, object]] = []

    def fake_guard(*args, **kwargs):
        calls.append(kwargs)
        return completed

    monkeypatch.setattr(
        bench_tool.harness_memory_guard, "guarded_completed_process", fake_guard
    )

    sample = bench_tool.measure_runtime(["tool"], label="unit", limits=limits)

    assert isinstance(sample, bench_tool.RunSample)
    assert sample.elapsed_s == 0.0125
    assert sample.stdout == "out"
    assert calls[0]["limits"] is limits


def test_measure_molt_run_uses_guard_child_elapsed(monkeypatch, tmp_path: Path) -> None:
    binary = tmp_path / "molt-bin"
    binary.write_text("binary", encoding="utf-8")
    completed = _guarded_result([str(binary)], 0, "out", "")
    completed.elapsed_s = 9.034
    completed.child_elapsed_s = 0.034
    limits = bench_tool.harness_memory_guard.limits_from_env("MOLT_BENCH", {})
    calls: list[dict[str, object]] = []

    def fake_guard(*args, **kwargs):
        calls.append(kwargs)
        return completed

    monkeypatch.setattr(
        bench_tool.harness_memory_guard, "guarded_completed_process", fake_guard
    )

    sample = bench_tool.measure_molt_run(binary, label="unit", limits=limits)

    assert isinstance(sample, bench_tool.RunSample)
    assert sample.elapsed_s == 0.034
    assert sample.stdout == "out"
    assert calls[0]["limits"] is limits


def test_runtime_observer_keeps_distinct_invalid_output_bytes_distinct() -> None:
    """Real children write b"\\xff" and b"\\xfe" through the actual guard.

    A replacement decoder maps both to U+FFFD, so parity would report a match;
    the shared observer must keep each byte and the parity check must refuse.
    """
    emit = (
        "import os, sys\n"
        "payload = b'raw' + bytes([int(sys.argv[1])]) + b'\\nend'\n"
        "os.write(1, payload)\n"
        "os.write(2, b'err:' + payload)\n"
    )
    limits = bench_tool.harness_memory_guard.limits_from_env("MOLT_BENCH", {})
    reference = bench_tool.collect_samples(
        lambda: bench_tool.measure_runtime(
            [sys.executable, "-I", "-S", "-c", emit, "255"],
            timeout_s=60.0,
            label="reference",
            limits=limits,
        ),
        1,
        warmup=1,
    )
    guest = bench_tool.collect_samples(
        lambda: bench_tool.measure_molt_run(
            Path(sys.executable),
            run_args=["-I", "-S", "-c", emit, "254"],
            timeout_s=60.0,
            label="guest",
            limits=limits,
        ),
        1,
        warmup=1,
    )
    for batch, byte in ((reference, b"\xff"), (guest, b"\xfe")):
        assert batch.ok, batch.failure
        for sample in (*batch.warmup_samples, *batch.samples):
            payload = b"raw" + byte + b"\nend"
            assert sample.stdout.encode("utf-8", "surrogateescape") == payload
            assert sample.stderr.encode("utf-8", "surrogateescape") == b"err:" + payload
    parity = bench_tool._output_parity_evidence(
        reference,
        guest,
        reference_runtime="cpython",
        reference_required=True,
        reference_reason="external_reference",
    )
    assert parity["checked"] is True
    assert parity["ok"] is False
    assert parity["reason"] == "stdout_mismatch"
    assert parity["stdout_match"] is False and parity["stderr_match"] is False
    assert parity["reference_stdout_sha256"] != parity["molt_stdout_sha256"]
    assert parity["reference_stderr_sha256"] != parity["molt_stderr_sha256"]


def test_measure_molt_run_classifies_runtime_fatal(monkeypatch, tmp_path: Path) -> None:
    binary = tmp_path / "molt-bin"
    binary.write_text("binary", encoding="utf-8")
    completed = _guarded_result(
        [str(binary)],
        1,
        "",
        "molt fatal: invalid object header before dec_ref\n",
    )
    completed.elapsed_s = 0.25

    monkeypatch.setattr(
        bench_tool.harness_memory_guard,
        "guarded_completed_process",
        lambda *args, **kwargs: completed,
    )

    failure = bench_tool.measure_molt_run(binary, label="unit")

    assert isinstance(failure, bench_tool.MoltFailure)
    assert failure.phase == "run"
    assert failure.status == "runtime_crash"
    assert failure.detail == "molt_runtime_invalid_object_header_before_dec_ref"
    assert failure.returncode == 1


def test_measure_molt_run_classifies_signal_exit(monkeypatch, tmp_path: Path) -> None:
    binary = tmp_path / "molt-bin"
    binary.write_text("binary", encoding="utf-8")
    completed = _guarded_result([str(binary)], -6, "", "")
    completed.elapsed_s = 0.1

    monkeypatch.setattr(
        bench_tool.harness_memory_guard,
        "guarded_completed_process",
        lambda *args, **kwargs: completed,
    )

    failure = bench_tool.measure_molt_run(binary, label="unit")

    assert isinstance(failure, bench_tool.MoltFailure)
    assert failure.status == "signal_exit"
    assert failure.signal is not None
    assert failure.signal["signal"] == 6


def test_measure_molt_run_classifies_rss_guard_failure(
    monkeypatch, tmp_path: Path
) -> None:
    binary = tmp_path / "molt-bin"
    binary.write_text("binary", encoding="utf-8")
    completed = _guarded_result([str(binary)], 137, "", "")
    completed.elapsed_s = 0.2
    completed.violation = bench_tool.memory_guard.RssViolation(
        pid=123,
        rss_kb=2 * 1024 * 1024,
        command="molt-bin",
        scope="process",
    )

    monkeypatch.setattr(
        bench_tool.harness_memory_guard,
        "guarded_completed_process",
        lambda *args, **kwargs: completed,
    )

    failure = bench_tool.measure_molt_run(binary, label="unit")

    assert isinstance(failure, bench_tool.MoltFailure)
    assert failure.status == "rss_limit_exceeded"
    assert failure.guard_violation == {
        "pid": 123,
        "rss_kb": 2 * 1024 * 1024,
        "rss_gb": 2.0,
        "command": "molt-bin",
        "scope": "process",
    }


def test_bench_batch_server_starts_in_guarded_process_group(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
) -> None:
    captured: dict[str, object] = {}

    class FakeClient:
        def __init__(self, cmd, **kwargs) -> None:
            captured["cmd"] = cmd
            captured.update(kwargs)

        def close(self, *, force: bool = False, timeout: float = 5.0) -> None:
            captured["force"] = force
            captured["closed"] = timeout

    monkeypatch.setattr(bench_tool, "BatchCompileServerClient", FakeClient)

    server = bench_tool._BenchBatchBuildServer(
        {
            "MOLT_EXT_ROOT": str(tmp_path),
            "CARGO_TARGET_DIR": str(tmp_path / "target"),
        }
    )
    assert captured == {}
    server.start()
    server.close()

    guard_context = captured["guard_context"]
    assert guard_context.prefix == "MOLT_BENCH"
    assert guard_context.limits.enabled is True
    assert captured["cmd"][:3] == [sys.executable, "-m", "molt.cli"]
    assert "process_group_kwargs" not in captured
    assert "force_close" not in captured
    assert captured["closed"] == 5.0
    assert captured["force"] is False


def test_bench_defaults_baseline_to_canonical_results_path() -> None:
    assert bench_tool.DEFAULT_BASELINE_PATH == (
        bench_tool.REPO_ROOT / "bench" / "results" / "baseline.json"
    )


def test_compare_baseline_rejects_incompatible_timing_metadata() -> None:
    current = {
        "timing_mode": "warm_throughput",
        "warmup": 1,
        "samples": 1,
        "benchmarks": {"bench.py": {"molt_cpython_ratio": 1.0}},
    }
    baseline = {
        "timing_mode": "cold_first_run",
        "warmup": 0,
        "samples": 1,
        "benchmarks": {"bench.py": {"molt_cpython_ratio": 0.5}},
    }

    assert bench_tool.compare_baseline(current, baseline, 0.15) == [
        "incompatible benchmark baseline: "
        "timing_mode differs: current='warm_throughput', baseline='cold_first_run'; "
        "warmup differs: current=1, baseline=0; "
        "regenerate the baseline with matching workload identity, timing settings and observed build profiles"
    ]


def test_bench_cli_passes_molt_profile(monkeypatch, tmp_path: Path) -> None:
    captured: dict[str, object] = {}

    monkeypatch.setattr(bench_tool, "_enable_line_buffering", lambda: None)
    monkeypatch.setattr(bench_tool, "_prune_backend_daemons", lambda env=None: None)
    monkeypatch.setattr(
        bench_tool,
        "bench_results",
        lambda *args, **kwargs: (
            captured.update(
                {
                    "molt_profile": args[10],
                    "benchmarks": args[0],
                    "use_molt_build_cache": kwargs["use_molt_build_cache"],
                }
            )
            or {}
        ),
    )
    monkeypatch.setattr(bench_tool, "_git_rev", lambda: "deadbeef")

    def fail_platform_platform() -> str:
        raise AssertionError("platform.platform() shells out on Windows")

    install_module_view(
        monkeypatch, "platform", platform, bench_tool, platform=fail_platform_platform
    )

    def write_json(path, payload, *, validate_inputs):
        validate_inputs()
        captured["inputs_validated"] = True
        captured["payload"] = payload

    monkeypatch.setattr(bench_tool, "write_json", write_json)
    monkeypatch.setattr(
        sys,
        "argv",
        [
            "tools/bench.py",
            "--molt-profile",
            "release",
            "--json-out",
            str(tmp_path / "results.json"),
            "--script",
            str(tmp_path / "bench_sample.py"),
        ],
    )
    (tmp_path / "bench_sample.py").write_text("print(1)\n", encoding="utf-8")

    bench_tool.main()

    assert captured["inputs_validated"] is True

    assert captured["molt_profile"] == "release"
    assert captured["benchmarks"] == [str(tmp_path / "bench_sample.py")]
    assert captured["use_molt_build_cache"] is True
    payload = captured["payload"]
    assert payload["system"]["platform"] == bench_tool._platform_label()
    assert payload["provenance"]["requested_profile"] == "release"
    assert "profile" not in payload["provenance"]


def test_bench_cli_defaults_molt_profile_to_release(
    monkeypatch, tmp_path: Path
) -> None:
    captured: dict[str, object] = {}

    monkeypatch.setattr(bench_tool, "_enable_line_buffering", lambda: None)
    monkeypatch.setattr(bench_tool, "_prune_backend_daemons", lambda env=None: None)
    monkeypatch.setattr(
        bench_tool,
        "bench_results",
        lambda *args, **kwargs: (
            captured.update(
                {
                    "molt_profile": args[10],
                    "use_molt_build_cache": kwargs["use_molt_build_cache"],
                }
            )
            or {}
        ),
    )
    monkeypatch.setattr(bench_tool, "_git_rev", lambda: "deadbeef")

    def write_json(path, payload, *, validate_inputs):
        validate_inputs()
        captured["inputs_validated"] = True

    monkeypatch.setattr(bench_tool, "write_json", write_json)
    monkeypatch.setattr(
        sys,
        "argv",
        [
            "tools/bench.py",
            "--json-out",
            str(tmp_path / "results.json"),
            "--script",
            str(tmp_path / "bench_sample.py"),
        ],
    )
    (tmp_path / "bench_sample.py").write_text("print(1)\n", encoding="utf-8")

    bench_tool.main()

    assert captured["inputs_validated"] is True

    assert captured["molt_profile"] == "release"
    assert captured["use_molt_build_cache"] is True


def test_bench_cli_can_disable_molt_build_cache(monkeypatch, tmp_path: Path) -> None:
    captured: dict[str, object] = {}

    monkeypatch.setattr(bench_tool, "_enable_line_buffering", lambda: None)
    monkeypatch.setattr(bench_tool, "_prune_backend_daemons", lambda env=None: None)
    monkeypatch.setattr(
        bench_tool,
        "bench_results",
        lambda *args, **kwargs: (
            captured.update({"use_molt_build_cache": kwargs["use_molt_build_cache"]})
            or {}
        ),
    )
    monkeypatch.setattr(bench_tool, "_git_rev", lambda: "deadbeef")

    def write_json(path, payload, *, validate_inputs):
        validate_inputs()
        captured["inputs_validated"] = True

    monkeypatch.setattr(bench_tool, "write_json", write_json)
    monkeypatch.setattr(
        sys,
        "argv",
        [
            "tools/bench.py",
            "--no-molt-build-cache",
            "--json-out",
            str(tmp_path / "results.json"),
            "--script",
            str(tmp_path / "bench_sample.py"),
        ],
    )
    (tmp_path / "bench_sample.py").write_text("print(1)\n", encoding="utf-8")

    bench_tool.main()

    assert captured["inputs_validated"] is True

    assert captured["use_molt_build_cache"] is False


def test_summarize_samples_retains_raw_sample_evidence() -> None:
    stats = bench_tool.summarize_samples([1.0, 1.2])

    assert stats["samples_s"] == [1.0, 1.2]


class _TempDirStub:
    def cleanup(self) -> None:
        pass


@pytest.mark.parametrize("recovery", ["explicit", "at_exit"])
def test_classified_retry_and_eviction_preserve_the_lane_guard(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    recovery: Literal["explicit", "at_exit"],
) -> None:
    order: list[str] = []
    finalizers: dict[Callable[..., None], Callable[[], None]] = {}

    def register(callback: Callable[..., None], *, force: bool) -> None:
        assert not finalizers
        finalizers[callback] = lambda: callback(force=force)

    def unregister(callback: Callable[..., None]) -> None:
        del finalizers[callback]

    class Sentinel:
        def __exit__(self, exc_type: object, exc: object, tb: object) -> None:
            order.append("guard closed")

    sentinel = Sentinel()

    def start_guard(
        _context: bench_tool.harness_memory_guard.HarnessExecutionContext,
        **_kwargs: object,
    ) -> Sentinel:
        order.append("guard opened")
        return sentinel

    class Client:
        def __init__(
            self,
            command: list[str],
            *,
            cwd: Path,
            borrowed_sentinel: Sentinel,
            start_local_sentinel: bool,
            **_kwargs: object,
        ) -> None:
            assert borrowed_sentinel is sentinel
            assert not start_local_sentinel
            self.cwd = cwd
            self.closed: list[tuple[bool, float]] = []
            self.close_error: RuntimeError | None = None
            clients.append(self)

        def close(self, *, force: bool, timeout: float) -> None:
            self.closed.append((force, timeout))
            error, self.close_error = self.close_error, None
            if error is not None:
                order.append("client close failed")
                raise error
            order.append("client closed")

    clients: list[Client] = []
    install_module_view(
        monkeypatch,
        "atexit",
        atexit,
        bench_tool,
        register=register,
        unregister=unregister,
    )
    monkeypatch.setattr(
        bench_tool.harness_memory_guard.HarnessExecutionContext,
        "start_repo_sentinel",
        start_guard,
    )
    monkeypatch.setattr(bench_tool, "BatchCompileServerClient", Client)
    server = bench_tool._BenchBatchBuildServer(
        {
            "MOLT_EXT_ROOT": str(tmp_path),
            "CARGO_TARGET_DIR": str(tmp_path / "target"),
        }
    )
    project = tmp_path / "sealed-project"
    project.mkdir()
    server.start()
    server.start(project)
    repository_client, failed_client = clients
    failure = bench_tool.MoltFailure(
        "build",
        "daemon_crash",
        1,
        False,
        0.1,
        detail="backend_daemon_empty_response",
    )
    try:
        bench_tool._restart_batch_server_for_retry(server, failure, source_cwd=project)
        assert repository_client.closed == []
        assert failed_client.closed == [(True, 5.0)]
        assert server.start() is repository_client
        assert server.start(project) is clients[2]
        third_project = tmp_path / "third-project"
        third_project.mkdir()
        server.start(third_project)
        assert repository_client.closed == [(False, 5.0)]
        assert clients[2].closed == []
        assert order == ["guard opened", "client closed", "client closed"]

        close_error = RuntimeError("pending child closure fixture")
        clients[2].close_error = close_error
        with pytest.raises(RuntimeError) as raised:
            server.close()
        assert raised.value is close_error
        assert order[-2:] == ["client close failed", "client closed"]
        assert list(finalizers) == [server.close]

        if recovery == "at_exit":
            finalizers[server.close]()
        else:
            server.close()
        assert clients[2].closed == [(False, 5.0), (recovery == "at_exit", 5.0)]
        assert clients[3].closed == [(False, 5.0)]
        assert order[-2:] == ["client closed", "guard closed"]
        assert not finalizers
    finally:
        server.close()
    assert order.count("guard closed") == 1


class _BatchServerStub:
    closed = False

    def __init__(
        self,
        env: Mapping[str, str],
        *,
        borrowed_sentinel: bench_tool.harness_memory_guard.RepoProcessMemorySentinel
        | None = None,
    ) -> None:
        self.env = env

    def close(self) -> None:
        self.closed = True


def _bench_results_with_mocked_native_outputs(
    monkeypatch,
    tmp_path: Path,
    *,
    cpython_outputs: list[tuple[str, str]],
    molt_outputs: list[tuple[str, str]],
    samples: int | None = None,
    warmup: int = 0,
    build_observation: dict | None = None,
) -> dict:
    script = tmp_path / "bench_native_output.py"
    script.write_text("print('real path is not executed')\n", encoding="utf-8")
    sample_count = samples if samples is not None else len(molt_outputs)
    cpython_iter = iter(cpython_outputs)
    molt_iter = iter(molt_outputs)

    monkeypatch.setattr(
        bench_tool, "_canonical_bench_env", lambda env: {"MOLT_EXT_ROOT": str(tmp_path)}
    )
    monkeypatch.setattr(bench_tool, "_BenchBatchBuildServer", _BatchServerStub)
    monkeypatch.setattr(
        bench_tool,
        "prepare_molt_binary",
        lambda *args, **kwargs: bench_tool.MoltBinary(
            tmp_path / "molt-bin", _TempDirStub(), 0.25, 64.0, build_observation
        ),
    )

    def fake_measure_runtime(*args, **kwargs):
        stdout, stderr = next(cpython_iter)
        return bench_tool.RunSample(2.0, stdout, stderr)

    def fake_measure_molt_run(*args, **kwargs):
        stdout, stderr = next(molt_iter)
        return bench_tool.RunSample(1.0, stdout, stderr)

    monkeypatch.setattr(bench_tool, "measure_runtime", fake_measure_runtime)
    monkeypatch.setattr(bench_tool, "measure_molt_run", fake_measure_molt_run)

    with _admitted_workloads([str(script)]) as workloads:
        return bench_tool.bench_results(
            [str(script)],
            sample_count,
            warmup,
            True,
            False,
            False,
            False,
            False,
            False,
            None,
            "release",
            tty=False,
            nuitka_cmd=None,
            pyodide_cmd=None,
            workloads=workloads,
        )[str(script)]


@pytest.mark.parametrize("wrong_warmup", [("wrong\n", ""), ("ok\n", "unexpected\n")])
def test_regular_benchmark_rejects_guest_warmup_output(
    monkeypatch, tmp_path, wrong_warmup
):
    result = _bench_results_with_mocked_native_outputs(
        monkeypatch,
        tmp_path,
        cpython_outputs=[("ok\n", ""), ("ok\n", "")],
        molt_outputs=[wrong_warmup, ("ok\n", "")],
        samples=1,
        warmup=1,
    )
    assert result["molt_output_parity"]["reason"] == "molt_unstable"
    assert result["molt_ok"] is False
    assert result["molt_time_s"] is None
    assert result["molt_speedup"] is None


@pytest.mark.parametrize("failure", ["exit", "timeout", "oracle"])
def test_failed_sealed_reference_prevents_compilation_and_guest_timing(
    monkeypatch, tmp_path, failure
):
    """A real guarded CPython child fails; its typed result stops the cell.

    The reference runs through the actual shared guard. Only the observation
    is recorded, so rc, streams, timeout, closure and the absence of any later
    compiler or guest launch come from the real boundary, not a mock.
    """
    import os

    from tests.tools.perf_scoreboard_fixtures import sealed_workload

    program, timeout_s = {
        "exit": (
            "import sys\n"
            "sys.stdout.write('partial reference\\n')\n"
            "sys.stderr.write('independent reference failed\\n')\n"
            "raise SystemExit(7)\n",
            60.0,
        ),
        "timeout": ("import time\ntime.sleep(60)\n", 1.0),
        "oracle": ("print('incorrect reference')", 60.0),
    }[failure]
    actual_guard = bench_tool.harness_memory_guard.guarded_completed_process
    observed = []

    def observe(command, **kwargs):
        result = actual_guard(command, **kwargs)
        observed.append((list(command), kwargs, result))
        return result

    monkeypatch.setattr(
        bench_tool.harness_memory_guard, "guarded_completed_process", observe
    )
    monkeypatch.setattr(
        bench_tool,
        "prepare_molt_binary",
        lambda *args, **kwargs: pytest.fail(
            "compiled without a qualified sealed reference"
        ),
    )
    monkeypatch.setattr(
        bench_tool,
        "measure_molt_run",
        lambda *args, **kwargs: pytest.fail("timed a guest without a reference"),
    )
    with sealed_workload(tmp_path, driver_source=program) as workload:
        result = bench_tool._bench_one(
            str(workload.script),
            1,
            1,
            {"cpython": [sys.executable, "-I", "-S", "-B"]},
            False,
            False,
            False,
            False,
            timeout_s,
            "release",
            workload=workload,
            tty=False,
            base_env=dict(os.environ),
            codon_root=tmp_path,
            nuitka_root=tmp_path,
            resolved_nuitka_cmd=None,
            resolved_pyodide_cmd=None,
            batch_server=_BatchServerStub({}),
            limits=bench_tool.harness_memory_guard.limits_from_env("MOLT_BENCH", {}),
        )[str(workload.script)]
        source_cwd = workload.source_cwd
        execution_script = workload.execution_script

    # The failed warmup is the only launch: no retry, build or guest run.
    ((command, kwargs, guarded),) = observed
    assert command[:4] == [sys.executable, "-I", "-S", "-B"]
    assert command[4] == "-c"  # explicit sealed import-root bootstrap
    assert command[-5:] == [
        str(execution_script),
        "1",
        str(source_cwd / "packages"),
        "data/input.txt",
        "7",
    ]
    assert kwargs["cwd"] == source_cwd
    assert kwargs["timeout"] == timeout_s
    assert (kwargs["encoding"], kwargs["errors"]) == ("utf-8", "surrogateescape")
    assert guarded.descendants_closed is True
    assert guarded.orphaned_process_groups == ()
    assert guarded.infrastructure_failure is None
    assert guarded.violation is None
    payload = result["molt_failure"]
    assert result["molt_failure_phase"] == payload["phase"] == "reference"
    assert result["molt_failure_infrastructure_failure"] is None
    assert result["molt_failure_guard_violation"] is None
    assert result["molt_failure_orphaned_process_groups"] == []
    if failure == "exit":
        assert guarded.timed_out is False
        assert result["molt_failure_status"] == "runtime_failed"
        assert result["molt_failure_returncode"] == 7
        assert result["molt_failure_child_returncode"] == 7
        assert result["molt_failure_timed_out"] is False
        assert payload["stdout_tail"] == "partial reference\n"
        assert payload["stderr_tail"] == "independent reference failed\n"
    elif failure == "oracle":
        assert guarded.returncode == 0
        assert guarded.timed_out is False
        assert result["molt_failure_status"] == "output_mismatch"
        assert result["molt_failure_returncode"] == 0
        assert result["molt_failure_child_returncode"] == 0
        assert payload["detail"] == "sealed_reference_oracle_mismatch"
        assert payload["stdout_tail"] == "incorrect reference\n"
    else:
        assert guarded.timed_out is True
        assert result["molt_failure_status"] == "timeout"
        assert (
            result["molt_failure_returncode"]
            == bench_tool.memory_guard.TIMEOUT_RETURN_CODE
        )
        assert result["molt_failure_timed_out"] is True
        # The killed child wrote no output of its own. The guard ends a timed
        # Python child with SIGABRT under -X faulthandler (HF-779), so its
        # stderr tail is the child's own stack dump; guard diagnostics are not
        # guest output.
        assert payload["stdout_tail"] is None
        assert payload["stderr_tail"].startswith("Fatal Python error: Aborted")
        assert "most recent call first" in payload["stderr_tail"]
        assert "memory_guard" not in payload["stderr_tail"]
    assert result["cpython_time_s"] is None
    assert result["cpython_samples_s"] == []
    assert result["cpython_warmup_samples_s"] == []
    assert result["molt_output_parity"]["reason"] == (
        "reference_oracle_mismatch" if failure == "oracle" else "reference_unavailable"
    )
    assert bench_tool._has_native_output_parity_failures(
        {"benchmarks": {str(workload.script): result}}
    ) is (failure == "oracle")
    assert result["molt_ok"] is False
    assert result["molt_time_s"] is None and result["molt_build_s"] is None
    assert result["molt_samples_s"] == []
    assert result["molt_speedup"] is None


def test_prepare_molt_binary_uses_batch_build_server(
    monkeypatch, tmp_path: Path
) -> None:
    script = tmp_path / "bench_sample.py"
    script.write_text("print(1)\n", encoding="utf-8")
    requests: list[tuple[dict[str, object], object, float]] = []

    class _FakeBatchServer:
        def request_build(
            self,
            params: dict[str, object],
            *,
            env_overrides,
            timeout_s: float,
            source_cwd: Path | None = None,
        ) -> dict[str, object]:
            requests.append((params, env_overrides, timeout_s))
            out_dir = Path(str(params["out_dir"]))
            output = out_dir / "bench_sample_molt"
            output.write_bytes(b"binary")
            return {
                "ok": True,
                "returncode": 0,
                "stdout": json.dumps({"data": {"output": str(output)}}),
                "stderr": "",
            }

    environment = {"BASE": "1", "MOLT_EXT_ROOT": str(tmp_path)}
    monkeypatch.setattr(bench_tool, "_canonical_bench_env", lambda env: environment)
    monkeypatch.setattr(bench_tool, "_prune_backend_daemons", lambda env=None: None)

    binary = bench_tool.prepare_molt_binary(
        str(script),
        [
            "--type-hints",
            "trust",
            "--stdlib-profile",
            "full",
            "--capabilities",
            "fs.read",
        ],
        env={},
        build_profile="release",
        batch_server=_FakeBatchServer(),
        build_timeout_s=12.5,
    )

    assert isinstance(binary, bench_tool.MoltBinary)
    try:
        assert binary.path.read_bytes() == b"binary"
        assert binary.size_kb > 0
        params, env_overrides, timeout_s = requests[0]
        assert timeout_s == 12.5
        assert params["file_path"] == str(script)
        assert params["profile"] == "release"
        assert params["type_hint_policy"] == "trust"
        assert params["stdlib_profile"] == "full"
        assert params["capabilities"] == "fs.read"
        assert params["trusted"] is True
        assert params["json_output"] is True
        assert params["cache"] is True
        assert dict(env_overrides) == {
            **environment,
            "MOLT_PROJECT_ROOT": str(bench_tool.REPO_ROOT.resolve()),
        }
        assert "env_overrides" not in params
        assert not {"codec", "type_hints", "type_facts", "backend"} & params.keys()
    finally:
        binary.temp_dir.cleanup()


def test_prepare_molt_binary_passes_cache_policy_to_batch_build_server(
    monkeypatch, tmp_path: Path
) -> None:
    script = tmp_path / "bench_sample.py"
    script.write_text("print(1)\n", encoding="utf-8")
    requests: list[dict[str, object]] = []

    class _FakeBatchServer:
        def request_build(
            self,
            params: dict[str, object],
            *,
            env_overrides,
            timeout_s: float,
            source_cwd: Path | None = None,
        ) -> dict[str, object]:
            del timeout_s
            requests.append(params)
            out_dir = Path(str(params["out_dir"]))
            output = out_dir / "bench_sample_molt"
            output.write_bytes(b"binary")
            return {
                "ok": True,
                "returncode": 0,
                "stdout": json.dumps({"data": {"output": str(output)}}),
                "stderr": "",
            }

    monkeypatch.setattr(
        bench_tool,
        "_canonical_bench_env",
        lambda env: {"BASE": "1", "MOLT_EXT_ROOT": str(tmp_path)},
    )
    monkeypatch.setattr(bench_tool, "_prune_backend_daemons", lambda env=None: None)

    binary = bench_tool.prepare_molt_binary(
        str(script),
        env={},
        batch_server=_FakeBatchServer(),
        use_molt_build_cache=False,
    )

    assert isinstance(binary, bench_tool.MoltBinary)
    try:
        assert requests[0]["cache"] is False
    finally:
        binary.temp_dir.cleanup()


@pytest.mark.parametrize("budget", [0.0, -1.0, float("nan"), float("inf"), 1e100])
def test_build_budget_is_validated_before_build_admission(
    monkeypatch: pytest.MonkeyPatch, budget: float
) -> None:
    monkeypatch.setattr(
        bench_tool,
        "_canonical_bench_env",
        lambda _: pytest.fail("invalid budget reached build admission"),
    )
    with pytest.raises(ValueError, match="build timeout must be positive and finite"):
        bench_tool.prepare_molt_binary("not-admitted.py", build_timeout_s=budget)


@pytest.mark.parametrize(
    "mode", ["matched", "stale", "later", "unrelated", "malformed"]
)
def test_native_batch_pipe_failure_reads_birth_bound_serialized_suite_trip(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    mode: Literal["matched", "stale", "later", "unrelated", "malformed"],
) -> None:
    from tools.batch_compile_client import BatchCompileServerClient
    from tools.memory_guard_core.harness_outcomes import SUITE_TRIP_FILE_ENV

    source = tmp_path / "bench_sample.py"
    source.write_text("print(1)\n", encoding="utf-8")
    marker = tmp_path / "suite-trip.json"
    script = tmp_path / "batch-fixture.py"
    script.write_text(
        "import json, sys, time\n"
        "from pathlib import Path\n"
        "from tools.memory_guard_core.harness_outcomes import publish_suite_trip\n"
        "mode, marker, custody, attempt = sys.argv[1:]\n"
        "request = json.loads(sys.stdin.readline())\n"
        "out_dir = Path(request['params']['out_dir'])\n"
        "Path(attempt).write_text(str(out_dir), encoding='utf-8')\n"
        "(out_dir / 'partial').write_bytes(b'fixture')\n"
        "if mode == 'recovered':\n"
        "    print(json.dumps({'id': request['id'], 'returncode': 1,\n"
        "                      'stderr': 'ordinary build failure after recovery'}), flush=True)\n"
        "elif mode == 'malformed':\n"
        "    Path(marker).write_text('{', encoding='utf-8')\n"
        "else:\n"
        "    pid, pgid, birth = json.loads(Path(custody).read_text(encoding='utf-8'))\n"
        "    observed = time.monotonic_ns()\n"
        "    if mode == 'stale':\n"
        "        observed = 1\n"
        "    elif mode == 'later':\n"
        "        observed += 60000000000\n"
        "    publish_suite_trip(Path(marker), {\n"
        "        'event': 'guard_tripped', 'message': 'serialized suite RSS incident',\n"
        "        'violation': {'pid': pgid, 'rss_kb': 73984, 'scope': 'process_tree',\n"
        "                      'command': 'fixture compiler'},\n"
        "        'shared_sentinel_event': {\n"
        "            'event': 'repo_process_guard_tripped', 'victim_pgid': pgid,\n"
        "            'observed_at_ns': observed,\n"
        "            'termination_claimed_at_ns': observed,\n"
        "            'violation': {'pgid': pgid, 'process_samples': [\n"
        "                {'pid': pid, 'started_at_ns': birth + (mode == 'unrelated')}]},\n"
        "            'termination': {'rss_triggered': True, 'attempted': True},\n"
        "        },\n"
        "    })\n",
        encoding="utf-8",
    )
    launches: list[Path] = []
    env = {
        **os.environ,
        "MOLT_EXT_ROOT": str(tmp_path),
        "PYTHONPATH": os.pathsep.join(map(str, (REPO_ROOT, REPO_ROOT / "src"))),
        SUITE_TRIP_FILE_ENV: str(marker),
    }

    def launch(
        _command: list[str],
        *,
        cwd: Path,
        env: Mapping[str, str],
        guard_context: bench_tool.harness_memory_guard.HarnessExecutionContext,
        reader_name: str,
        borrowed_sentinel: bench_tool.harness_memory_guard.RepoProcessMemorySentinel
        | None,
        start_local_sentinel: bool,
    ) -> BatchCompileServerClient:
        index = len(launches)
        attempt = tmp_path / f"attempt-{index}"
        identity = tmp_path / f"identity-{index}.json"
        client = BatchCompileServerClient(
            [
                sys.executable,
                "-B",
                str(script),
                mode if index == 0 else "recovered",
                str(marker),
                str(identity),
                str(attempt),
            ],
            cwd=cwd,
            env=env,
            guard_context=guard_context,
            reader_name=reader_name,
            borrowed_sentinel=borrowed_sentinel,
            start_local_sentinel=start_local_sentinel,
        )
        child = client.child_process
        try:
            assert child.started_at_ns is not None and child.started_at_ns > 0
            identity.write_text(
                json.dumps([child.pid, child.pgid or child.pid, child.started_at_ns]),
                encoding="utf-8",
            )
        except BaseException:
            client.close(force=True)
            raise
        launches.append(attempt)
        return client

    monkeypatch.setattr(bench_tool, "BatchCompileServerClient", launch)
    monkeypatch.setattr(bench_tool, "_canonical_bench_env", lambda _: env)
    monkeypatch.setattr(bench_tool, "_prune_backend_daemons", lambda _: None)
    install_module_view(
        monkeypatch, "time", time, bench_tool, sleep=lambda seconds: None
    )
    batch = bench_tool._BenchBatchBuildServer(env)
    try:
        failure = bench_tool.prepare_molt_binary(
            str(source), env=env, batch_server=batch, build_timeout_s=15.0
        )
    finally:
        batch.close(force=True)

    assert isinstance(failure, bench_tool.MoltFailure)
    for attempt in launches:
        assert not Path(attempt.read_text(encoding="utf-8")).exists()
    if mode == "matched":
        assert len(launches) == 1
        assert failure.status == "rss_limit_exceeded"
        assert failure.detail == "batch_server_closed_response_pipe"
        assert "closed response pipe" in failure.stderr
        assert failure.guard_violation is not None
        assert failure.guard_violation["rss_kb"] == 73984
        assert failure.guard_violation["command"] == "fixture compiler"
        assert failure.log_refs == ({"kind": "suite_rss_trip", "path": str(marker)},)
    elif mode == "malformed":
        assert len(launches) == 1
        assert failure.status == "infrastructure_error"
        assert failure.guard_violation is None
        assert failure.infrastructure_failure is not None
        assert failure.infrastructure_failure.phase == "rss_trip_evidence"
    else:
        assert len(launches) == 2
        assert failure.status == "build_failed"
        assert failure.guard_violation is None
        assert failure.stderr == "ordinary build failure after recovery"


@pytest.mark.parametrize(
    "route,observation",
    [
        ("lane", "during"),
        ("lane", "earlier"),
        ("lane", "later"),
        ("outer_daemon", "scan_before"),
        ("outer_pipe", "scan_before"),
    ],
)
@pytest.mark.usefixtures("session_sentinel_paused", "no_ambient_guard_caps")
def test_native_batch_incidents_use_the_sentinel_that_owns_the_suite(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    route: Literal["lane", "outer_daemon", "outer_pipe"],
    observation: Literal["during", "earlier", "later", "scan_before"],
) -> None:
    from tools import harness_memory_guard as guard, process_sentinel
    from tools.batch_compile_client import BatchCompileServerClient
    from tools.memory_guard_core.harness_outcomes import SUITE_TRIP_FILE_ENV

    source = tmp_path / "bench_sample.py"
    source.write_text("print(1)\n", encoding="utf-8")
    release = tmp_path / "daemon-incident"
    diagnostic = "backend daemon returned empty response"
    adopted = guard.memory_guard.ProcessSample(
        94_001, 1, 64 * 1024, "adopted daemon fixture", pgid=94_001, started_at_ns=51
    )
    launches: list[BatchCompileServerClient] = []
    sentinel_paths: list[Path] = []
    terminators: list[int] = []
    env = {**os.environ, "MOLT_EXT_ROOT": str(tmp_path)}
    env.pop(SUITE_TRIP_FILE_ENV, None)
    make_sentinel = guard.repo_process_sentinel
    default_start = guard.HarnessExecutionContext.start_repo_sentinel

    def stop_test_daemon(pgid: int, **_kwargs: object) -> None:
        terminators.append(pgid)
        release.write_text("callback completed\n", encoding="utf-8")

    def controlled_sentinel(
        *,
        repo_root: Path,
        artifact_root: Path,
        label: str,
        limits: guard.HarnessMemoryLimits | None = None,
    ) -> guard.RepoProcessMemorySentinel:
        sentinel = make_sentinel(
            repo_root=repo_root,
            artifact_root=artifact_root,
            label=label,
            limits=guard.HarnessMemoryLimits(True, 0.01, 0.02, 0.03, 0.1),
            drain_on_exit=False,
        )
        sentinel_paths.append(sentinel.events_path)
        execution.setattr(sentinel, "_run", lambda: None)

        def adopted_groups() -> list[process_sentinel.ProcessGroup]:
            observed_at = time.monotonic_ns()
            if observation in {"earlier", "scan_before"}:
                observed_at = 1
            sentinel._sample_observed_at_ns = observed_at
            if route == "outer_pipe":
                child = launches[0].child_process
                pgid = child.pgid or child.pid
                victim = guard.memory_guard.ProcessSample(
                    child.pid,
                    os.getpid(),
                    64 * 1024,
                    "batch fixture",
                    pgid=pgid,
                    started_at_ns=child.started_at_ns,
                )
                return [process_sentinel.ProcessGroup(pgid, (victim,), True)]
            # The suite lease owns this process. No batch ancestry is available.
            sentinel._suite_adopted_pids = {adopted.pid}
            return [process_sentinel.ProcessGroup(adopted.pid, (adopted,), True)]

        execution.setattr(sentinel, "_current_groups", adopted_groups)
        return sentinel

    def start_lane_sentinel(
        context: guard.HarnessExecutionContext, *, label: str, **_kwargs: object
    ) -> guard.RepoProcessMemorySentinel:
        assert route == "lane"
        return controlled_sentinel(
            repo_root=context.repo_root, artifact_root=tmp_path, label=label
        ).__enter__()

    def claim_clock_ns() -> int:
        now = time.monotonic_ns()
        if observation == "earlier":
            return 1
        if observation == "later":
            return now + 60_000_000_000
        return now

    class FixtureClient(BatchCompileServerClient):
        def _readline(
            self,
            deadline: float,
            *,
            allow_closing: bool = False,
            clock: Callable[[], float] | None = None,
        ) -> str:
            if self is launches[0] and not release.exists():
                assert self._guard_sentinel is None
                sentinel = self._borrowed_sentinel
                assert sentinel is not None
                sentinel.scan_once()
            return super()._readline(deadline, allow_closing=allow_closing, clock=clock)

    def launch(
        _command: list[str],
        *,
        cwd: Path,
        env: Mapping[str, str],
        guard_context: guard.HarnessExecutionContext,
        reader_name: str,
        borrowed_sentinel: guard.RepoProcessMemorySentinel | None,
        start_local_sentinel: bool,
    ) -> BatchCompileServerClient:
        if route != "lane":
            assert default_start(guard_context, label="nested-client") is None
        message = (
            "ordinary build failure after recovery"
            if launches
            else "pipe"
            if route == "outer_pipe"
            else diagnostic
        )
        client = FixtureClient(
            [
                sys.executable,
                "-B",
                "-c",
                "import json, sys, time\n"
                "from pathlib import Path\n"
                "request = json.loads(sys.stdin.readline())\n"
                "while not Path(sys.argv[1]).exists():\n"
                "    time.sleep(0.01)\n"
                "if sys.argv[2] != 'pipe':\n"
                "    print(json.dumps({'id': request['id'], 'returncode': 1,\n"
                "                      'stderr': sys.argv[2]}), flush=True)\n",
                str(release),
                message,
            ],
            cwd=cwd,
            env=env,
            guard_context=guard_context,
            reader_name=reader_name,
            borrowed_sentinel=borrowed_sentinel,
            start_local_sentinel=start_local_sentinel,
        )
        launches.append(client)
        return client

    def build(
        *_args: object,
        batch_server: bench_tool._BenchBatchBuildServer,
        **_kwargs: object,
    ) -> dict[str, bench_tool.MoltBinary | bench_tool.MoltFailure]:
        return {
            "build": bench_tool.prepare_molt_binary(
                str(source), env=env, batch_server=batch_server, build_timeout_s=15.0
            )
        }

    admission = (
        contextlib.nullcontext(None)
        if route == "lane"
        else _admitted_workloads([str(source)])
    )
    # Source admission owns compiler and SDK probes. Install incident fixtures
    # only while the batch or benchmark suite owns the running processes.
    with admission as workloads, monkeypatch.context() as execution:
        execution.setattr(
            guard.HarnessExecutionContext, "start_repo_sentinel", start_lane_sentinel
        )
        execution.setattr(guard, "repo_process_sentinel", controlled_sentinel)
        execution.setattr(guard, "_claim_terminated_pgid", lambda _: True)
        execution.setattr(process_sentinel, "terminate_group", stop_test_daemon)
        execution.setattr(bench_tool, "BatchCompileServerClient", launch)
        execution.setattr(bench_tool, "_canonical_bench_env", lambda _: env)
        execution.setattr(bench_tool, "_prune_backend_daemons", lambda _: None)
        install_module_view(
            execution, "time", time, bench_tool, sleep=lambda seconds: None
        )
        install_module_view(execution, "time", time, guard, monotonic_ns=claim_clock_ns)

        if workloads is None:
            batch = bench_tool._BenchBatchBuildServer(env)
            try:
                failure = build(batch_server=batch)["build"]
            finally:
                batch.close(force=True)
        else:
            execution.setattr(bench_tool, "_bench_one", build)
            data = bench_tool.bench_results(
                [str(source)],
                1,
                0,
                False,
                False,
                False,
                False,
                False,
                False,
                None,
                "release",
                workloads=workloads,
                tty=False,
                nuitka_cmd=None,
                pyodide_cmd=None,
                artifact_root=tmp_path,
            )
            failure = data["build"]

    assert len(sentinel_paths) == 1
    event = json.loads(sentinel_paths[0].read_text(encoding="utf-8").splitlines()[0])
    assert terminators == [event["victim_pgid"]]
    assert event["custody_ancestry"] == []
    assert isinstance(failure, bench_tool.MoltFailure)
    if observation == "scan_before":
        assert event["observed_at_ns"] == 1
        assert event["termination_claimed_at_ns"] > event["observed_at_ns"]
    if route == "outer_pipe":
        assert len(launches) == 1
        assert failure.status == "rss_limit_exceeded"
        assert failure.detail == "batch_server_closed_response_pipe"
        assert failure.guard_violation is not None
        assert failure.guard_violation["rss_kb"] == 64 * 1024
        assert failure.log_refs == (
            {"kind": "suite_rss_trip", "path": str(sentinel_paths[0])},
        )
        return
    assert event["victim_pgid"] == adopted.pid
    assert failure.guard_violation is None
    if observation in {"during", "scan_before"}:
        assert len(launches) == 1
        assert failure.status == "infrastructure_error"
        assert failure.detail == "backend_daemon_empty_response"
        assert failure.stderr == diagnostic
        assert failure.infrastructure_failure is not None
        assert failure.infrastructure_failure.phase == "rss_trip_evidence"
        assert failure.log_refs == (
            {"kind": "suite_rss_trip", "path": str(sentinel_paths[0])},
        )
    else:
        assert len(launches) == 2
        assert failure.status == "build_failed"
        assert failure.stderr == "ordinary build failure after recovery"


def test_prepare_molt_binary_classifies_batch_build_timeout(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    script = tmp_path / "bench_sample.py"
    script.write_text("print(1)\n", encoding="utf-8")
    requests: list[tuple[Path, float]] = []
    prunes: list[Mapping[str, str]] = []
    restarts: list[Path | None] = []
    diagnostic = "batch compile server response timed out: first build"

    class _TimeoutBatchServer:
        def request_build(
            self,
            params: dict[str, object],
            *,
            env_overrides: Mapping[str, str],
            timeout_s: float,
            source_cwd: Path | None = None,
        ) -> dict[str, object]:
            out_dir = Path(str(params["out_dir"]))
            (out_dir / "partial").write_bytes(b"interrupted build")
            requests.append((out_dir, timeout_s))
            raise TimeoutError(diagnostic)

        def restart(self, source_cwd: Path | None = None) -> None:
            restarts.append(source_cwd)

    def unexpected_sleep(seconds: float) -> None:
        pytest.fail(f"timed-out build reached retry backoff of {seconds}s")

    monkeypatch.setattr(
        bench_tool,
        "_canonical_bench_env",
        lambda env: {"BASE": "1", "MOLT_EXT_ROOT": str(tmp_path)},
    )
    monkeypatch.setattr(bench_tool, "_prune_backend_daemons", prunes.append)
    install_module_view(
        monkeypatch,
        "time",
        time,
        bench_tool,
        sleep=unexpected_sleep,
    )

    failure = bench_tool.prepare_molt_binary(
        str(script),
        env={},
        batch_server=_TimeoutBatchServer(),
        build_timeout_s=0.25,
    )

    assert isinstance(failure, bench_tool.MoltFailure)
    assert failure.phase == "build"
    assert failure.status == "timeout"
    assert failure.returncode == bench_tool.memory_guard.TIMEOUT_RETURN_CODE
    assert failure.timed_out is True
    assert failure.detail == "batch_server_response_timeout"
    assert failure.stderr == diagnostic
    assert len(requests) == 1
    build_directory, timeout_s = requests[0]
    assert timeout_s == 0.25
    assert not build_directory.exists()
    assert len(prunes) == 1  # Initial maintenance only.
    assert restarts == [bench_tool.REPO_ROOT.resolve()]  # Close this project's stream.


def test_host_capacity_refusal_is_infrastructure_not_a_build_failure() -> None:
    """A build the host cannot hold says nothing about the program."""
    refused = bench_tool._classified_molt_failure(
        phase="build",
        returncode=2,
        stderr="error: build capacity admission rejected: /t has 1 bytes available",
        elapsed_s=0.1,
        default_status="build_failed",
    )
    assert (refused.status, refused.detail) == (
        "infrastructure_error",
        bench_tool.HOST_CAPACITY_REJECTED,
    )
    compile_error = bench_tool._classified_molt_failure(
        phase="build",
        returncode=1,
        stderr="error: unsupported construct at line 3",
        elapsed_s=0.1,
        default_status="build_failed",
    )
    assert compile_error.status == "build_failed"


def test_prepare_molt_binary_restarts_batch_server_after_protocol_desync(
    monkeypatch, tmp_path: Path
) -> None:
    script = tmp_path / "bench_sample.py"
    script.write_text("print(1)\n", encoding="utf-8")
    restarts: list[bool] = []
    requests: list[dict[str, object]] = []

    class _DesyncThenSuccessBatchServer:
        def request_build(
            self,
            params: dict[str, object],
            *,
            env_overrides,
            timeout_s: float,
            source_cwd: Path | None = None,
        ) -> dict[str, object]:
            del timeout_s
            requests.append(params)
            if len(requests) == 1:
                raise bench_tool.BatchCompileProtocolError(
                    "batch compile response id mismatch",
                    expected_id=1,
                    actual_id=0,
                    op="build",
                    raw_response='{"id": 0, "ok": true}',
                )
            out_dir = Path(str(params["out_dir"]))
            output = out_dir / "bench_sample_molt"
            output.write_bytes(b"binary")
            return {
                "ok": True,
                "returncode": 0,
                "stdout": json.dumps({"data": {"output": str(output)}}),
                "stderr": "",
            }

        def restart(self, source_cwd: Path | None = None) -> None:
            restarts.append(True)

    monkeypatch.setattr(
        bench_tool,
        "_canonical_bench_env",
        lambda env: {"BASE": "1", "MOLT_EXT_ROOT": str(tmp_path)},
    )
    monkeypatch.setattr(bench_tool, "_prune_backend_daemons", lambda env=None: None)
    install_module_view(
        monkeypatch,
        "time",
        time,
        bench_tool,
        sleep=lambda seconds: None,
    )

    binary = bench_tool.prepare_molt_binary(
        str(script),
        env={},
        batch_server=_DesyncThenSuccessBatchServer(),
    )

    assert isinstance(binary, bench_tool.MoltBinary)
    try:
        assert restarts == [True]
        assert len(requests) == 2
    finally:
        binary.temp_dir.cleanup()


def test_prepare_molt_binary_logs_and_restarts_after_classified_retry(
    monkeypatch, tmp_path: Path, capsys
) -> None:
    script = tmp_path / "bench_sample.py"
    script.write_text("print(1)\n", encoding="utf-8")
    requests: list[dict[str, object]] = []
    restarts: list[Path | None] = []
    source_project = tmp_path / "sealed-project"
    source_project.mkdir()
    selected_projects: list[Path | None] = []

    class _DaemonFailureThenSuccessBatchServer:
        def request_build(
            self,
            params: dict[str, object],
            *,
            env_overrides,
            timeout_s: float,
            source_cwd: Path | None = None,
        ) -> dict[str, object]:
            del timeout_s
            requests.append(params)
            selected_projects.append(source_cwd)
            if len(requests) == 1:
                return {
                    "ok": False,
                    "returncode": 1,
                    "stdout": "",
                    "stderr": (
                        "Backend daemon compile failed: "
                        "backend daemon returned empty response"
                    ),
                }
            out_dir = Path(str(params["out_dir"]))
            output = out_dir / "bench_sample_molt"
            output.write_bytes(b"binary")
            return {
                "ok": True,
                "returncode": 0,
                "stdout": json.dumps({"data": {"output": str(output)}}),
                "stderr": "",
            }

        def restart(self, source_cwd: Path | None = None) -> None:
            restarts.append(source_cwd)

    monkeypatch.setattr(
        bench_tool,
        "_canonical_bench_env",
        lambda env: {"BASE": "1", "MOLT_EXT_ROOT": str(tmp_path)},
    )
    monkeypatch.setattr(bench_tool, "_prune_backend_daemons", lambda env=None: None)
    install_module_view(
        monkeypatch,
        "time",
        time,
        bench_tool,
        sleep=lambda seconds: None,
    )

    binary = bench_tool.prepare_molt_binary(
        str(script),
        env={},
        batch_server=_DaemonFailureThenSuccessBatchServer(),
        source_cwd=source_project,
    )

    assert isinstance(binary, bench_tool.MoltBinary)
    try:
        assert restarts == [source_project]
        assert selected_projects == [source_project, source_project]
        assert len(requests) == 2
        captured = capsys.readouterr()
        assert "status=daemon_crash" in captured.err
        assert "detail=backend_daemon_empty_response" in captured.err
        assert "backend daemon returned empty response" in captured.err
        assert (
            "Backend build failed (status=daemon_crash "
            "detail=backend_daemon_empty_response); "
            "pruning stale daemons and retrying..."
        ) in captured.err
    finally:
        binary.temp_dir.cleanup()


def test_prepare_molt_binary_classifies_backend_daemon_empty_response(
    monkeypatch, tmp_path: Path
) -> None:
    script = tmp_path / "bench_sample.py"
    script.write_text("print(1)\n", encoding="utf-8")
    requests: list[dict[str, object]] = []

    class _DaemonFailureBatchServer:
        def request_build(
            self,
            params: dict[str, object],
            *,
            env_overrides,
            timeout_s: float,
            source_cwd: Path | None = None,
        ) -> dict[str, object]:
            del timeout_s
            requests.append(params)
            return {
                "ok": False,
                "returncode": 1,
                "stdout": "",
                "stderr": (
                    "Backend daemon compile failed: "
                    "backend daemon returned empty response"
                ),
            }

    monkeypatch.setattr(
        bench_tool,
        "_canonical_bench_env",
        lambda env: {"BASE": "1", "MOLT_EXT_ROOT": str(tmp_path)},
    )
    monkeypatch.setattr(bench_tool, "_prune_backend_daemons", lambda env=None: None)
    install_module_view(
        monkeypatch,
        "time",
        time,
        bench_tool,
        sleep=lambda seconds: None,
    )

    failure = bench_tool.prepare_molt_binary(
        str(script),
        env={},
        batch_server=_DaemonFailureBatchServer(),
    )

    assert isinstance(failure, bench_tool.MoltFailure)
    assert len(requests) == 2
    assert failure.phase == "build"
    assert failure.status == "daemon_crash"
    assert failure.detail == "backend_daemon_empty_response"
    assert failure.returncode == 1
    assert "backend daemon returned empty response" in (failure.message or "")


def test_prepare_molt_binary_preserves_native_runtime_failure_without_retry(
    monkeypatch, tmp_path: Path
) -> None:
    script = tmp_path / "bench_sample.py"
    script.write_text("print(1)\n", encoding="utf-8")
    evidence_path = tmp_path / "native-runtime-cargo.json"
    requests: list[dict[str, object]] = []
    prunes: list[dict[str, str] | None] = []

    class _CargoFailureBatchServer:
        def request_build(
            self,
            params: dict[str, object],
            *,
            env_overrides,
            timeout_s: float,
            source_cwd: Path | None = None,
        ) -> dict[str, object]:
            del timeout_s
            requests.append(params)
            payload = {
                "schema_version": "1.0",
                "command": "build",
                "status": "error",
                "data": {
                    "returncode": 2,
                    "runtime_build_failure": {
                        "stage": "cargo",
                        "summary": "error[E0425]: synthetic compiler failure",
                        "evidence_path": str(evidence_path),
                        "returncode": 101,
                        "timed_out": False,
                    },
                },
                "warnings": [],
                "errors": [
                    "native runtime staticlib build failed stage=cargo; "
                    "first_error='error[E0425]: synthetic compiler failure'"
                ],
            }
            return {
                "ok": False,
                "returncode": 2,
                "stdout": json.dumps(payload),
                "stderr": "",
            }

    monkeypatch.setattr(
        bench_tool,
        "_canonical_bench_env",
        lambda env: {"BASE": "1", "MOLT_EXT_ROOT": str(tmp_path)},
    )
    monkeypatch.setattr(
        bench_tool,
        "_prune_backend_daemons",
        lambda env=None: (prunes.append(env), 0)[1],
    )
    install_module_view(
        monkeypatch,
        "time",
        time,
        bench_tool,
        sleep=lambda seconds: None,
    )

    failure = bench_tool.prepare_molt_binary(
        str(script),
        env={},
        batch_server=_CargoFailureBatchServer(),
    )

    assert isinstance(failure, bench_tool.MoltFailure)
    assert len(requests) == 1
    assert len(prunes) == 1
    assert failure.detail == "native_runtime_staticlib_build_failed"
    assert failure.status == "build_failed"
    assert failure.log_refs == (
        {"kind": "native_runtime_build_failure", "path": str(evidence_path)},
    )
    serialized = bench_tool.molt_failure_payload(failure)
    assert serialized["log_refs"] == [
        {"kind": "native_runtime_build_failure", "path": str(evidence_path)}
    ]
    assert "synthetic compiler failure" in str(serialized["message"])


def test_bench_results_records_raw_native_sample_arrays(
    monkeypatch, tmp_path: Path
) -> None:
    entry = _bench_results_with_mocked_native_outputs(
        monkeypatch,
        tmp_path,
        cpython_outputs=[("same\n", ""), ("same\n", "")],
        molt_outputs=[("same\n", ""), ("same\n", "")],
    )

    assert entry["cpython_samples_s"] == [2.0, 2.0]
    assert entry["molt_samples_s"] == [1.0, 1.0]
    assert entry["molt_time_s"] == 1.0
    assert entry["molt_ok"] is True
    assert entry["molt_output_parity"]["ok"] is True
    assert entry["molt_output_parity"]["reason"] == "match"


def test_bench_results_records_warmup_samples_separately(
    monkeypatch, tmp_path: Path
) -> None:
    entry = _bench_results_with_mocked_native_outputs(
        monkeypatch,
        tmp_path,
        cpython_outputs=[("same\n", ""), ("same\n", ""), ("same\n", "")],
        molt_outputs=[("same\n", ""), ("same\n", ""), ("same\n", "")],
        samples=2,
        warmup=1,
    )

    assert entry["cpython_warmup_samples_s"] == [2.0]
    assert entry["cpython_samples_s"] == [2.0, 2.0]
    assert entry["molt_warmup_samples_s"] == [1.0]
    assert entry["molt_samples_s"] == [1.0, 1.0]
    assert entry["molt_time_s"] == 1.0
    assert entry["molt_ok"] is True


def test_bench_results_gates_molt_ok_on_stdout_mismatch(
    monkeypatch, tmp_path: Path
) -> None:
    entry = _bench_results_with_mocked_native_outputs(
        monkeypatch,
        tmp_path,
        cpython_outputs=[("expected\n", "")],
        molt_outputs=[("actual\n", "")],
    )

    assert entry["molt_ok"] is False
    assert entry["molt_time_s"] is None
    assert entry["molt_speedup"] is None
    assert entry["molt_output_parity"]["checked"] is True
    assert entry["molt_output_parity"]["ok"] is False
    assert entry["molt_output_parity"]["reason"] == "stdout_mismatch"
    assert entry["molt_output_parity"]["stdout_match"] is False
    assert "expected" not in json.dumps(entry["molt_output_parity"])
    assert "actual" not in json.dumps(entry["molt_output_parity"])


def test_bench_results_gates_molt_ok_on_stderr_mismatch(
    monkeypatch, tmp_path: Path
) -> None:
    entry = _bench_results_with_mocked_native_outputs(
        monkeypatch,
        tmp_path,
        cpython_outputs=[("", "expected diagnostic\n")],
        molt_outputs=[("", "actual diagnostic\n")],
    )

    assert entry["molt_ok"] is False
    assert entry["molt_time_s"] is None
    assert entry["molt_output_parity"]["reason"] == "stderr_mismatch"
    assert entry["molt_output_parity"]["stdout_match"] is True
    assert entry["molt_output_parity"]["stderr_match"] is False


def test_bench_results_rejects_unstable_cpython_reference(
    monkeypatch, tmp_path: Path
) -> None:
    entry = _bench_results_with_mocked_native_outputs(
        monkeypatch,
        tmp_path,
        cpython_outputs=[("first\n", ""), ("second\n", "")],
        molt_outputs=[("first\n", ""), ("first\n", "")],
    )

    assert entry["molt_ok"] is False
    assert entry["molt_time_s"] is None
    assert entry["molt_output_parity"]["checked"] is True
    assert entry["molt_output_parity"]["ok"] is False
    assert entry["molt_output_parity"]["reason"] == "reference_unstable"


@pytest.mark.parametrize("stdout", ["1249975000\n", "incorrect\n"])
def test_bench_results_skips_external_reference_for_molt_only_intrinsic_benchmark(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, stdout: str
) -> None:
    script = REPO_ROOT / "tests" / "benchmarks" / "bench_channel_throughput.py"

    monkeypatch.setattr(
        bench_tool, "_canonical_bench_env", lambda env: {"MOLT_EXT_ROOT": str(tmp_path)}
    )
    monkeypatch.setattr(bench_tool, "_BenchBatchBuildServer", _BatchServerStub)
    monkeypatch.setattr(
        bench_tool,
        "prepare_molt_binary",
        lambda *args, **kwargs: bench_tool.MoltBinary(
            tmp_path / "molt-bin", _TempDirStub(), 0.25, 64.0
        ),
    )
    monkeypatch.setattr(
        bench_tool,
        "measure_molt_run",
        lambda *args, **kwargs: bench_tool.RunSample(1.0, stdout, ""),
    )

    def fail_external_reference(*args, **kwargs):
        raise AssertionError("Molt-only intrinsic benchmark ran an external baseline")

    monkeypatch.setattr(bench_tool, "measure_runtime", fail_external_reference)

    with _admitted_workloads([str(script)]) as workloads:
        entry = bench_tool.bench_results(
            [str(script)],
            1,
            0,
            True,
            False,
            False,
            False,
            False,
            False,
            None,
            "release",
            tty=False,
            nuitka_cmd=None,
            pyodide_cmd=None,
            workloads=workloads,
        )["tests/benchmarks/bench_channel_throughput.py"]

    assert entry["reference_runtime"] == "molt"
    assert (
        entry["reference_reason"]
        == "molt_runtime_intrinsics_without_external_reference"
    )
    assert entry["cpython_time_s"] is None
    assert entry["cpython_samples_s"] is None
    assert entry["molt_ok"] == (stdout == "1249975000\n")
    assert entry["molt_output_parity"] == {
        "checked": False,
        "ok": None,
        "reference_runtime": "molt",
        "reason": "molt_runtime_intrinsics_without_external_reference",
        "stdout_match": None,
        "stderr_match": None,
        "reference_stdout_sha256": None,
        "molt_stdout_sha256": None,
        "reference_stderr_sha256": None,
        "molt_stderr_sha256": None,
    }


def test_bench_results_custom_same_basename_keeps_external_reference(
    monkeypatch, tmp_path: Path
) -> None:
    script = tmp_path / "bench_channel_throughput.py"
    script.write_text("print('custom')\n", encoding="utf-8")

    monkeypatch.setattr(
        bench_tool, "_canonical_bench_env", lambda env: {"MOLT_EXT_ROOT": str(tmp_path)}
    )
    monkeypatch.setattr(bench_tool, "_BenchBatchBuildServer", _BatchServerStub)
    monkeypatch.setattr(
        bench_tool,
        "prepare_molt_binary",
        lambda *args, **kwargs: bench_tool.MoltBinary(
            tmp_path / "molt-bin", _TempDirStub(), 0.25, 64.0
        ),
    )
    monkeypatch.setattr(
        bench_tool,
        "measure_molt_run",
        lambda *args, **kwargs: bench_tool.RunSample(1.0, "custom\n", ""),
    )
    monkeypatch.setattr(
        bench_tool,
        "measure_runtime",
        lambda *args, **kwargs: bench_tool.RunSample(2.0, "custom\n", ""),
    )

    with _admitted_workloads([str(script)]) as workloads:
        entry = bench_tool.bench_results(
            [str(script)],
            1,
            0,
            True,
            False,
            False,
            False,
            False,
            False,
            None,
            "release",
            tty=False,
            nuitka_cmd=None,
            pyodide_cmd=None,
            workloads=workloads,
        )[str(script)]

    assert entry["reference_runtime"] == "cpython"
    assert entry["reference_reason"] == "cpython_reference"
    assert entry["cpython_time_s"] == 2.0
    assert entry["molt_output_parity"]["checked"] is True
    assert entry["molt_output_parity"]["reference_runtime"] == "cpython"


def test_bench_results_records_molt_build_failure_contract(
    monkeypatch, tmp_path: Path
) -> None:
    script = tmp_path / "bench_build_failure.py"
    script.write_text("print('not built')\n", encoding="utf-8")
    failure = bench_tool.MoltFailure(
        phase="build",
        status="daemon_crash",
        returncode=1,
        timed_out=False,
        elapsed_s=208.19,
        detail="backend_daemon_empty_response",
        message="Backend daemon compile failed: backend daemon returned empty response",
    )

    monkeypatch.setattr(
        bench_tool, "_canonical_bench_env", lambda env: {"MOLT_EXT_ROOT": str(tmp_path)}
    )
    monkeypatch.setattr(bench_tool, "_BenchBatchBuildServer", _BatchServerStub)
    monkeypatch.setattr(
        bench_tool, "prepare_molt_binary", lambda *args, **kwargs: failure
    )

    with _admitted_workloads([str(script)]) as workloads:
        entry = bench_tool.bench_results(
            [str(script)],
            1,
            0,
            False,
            False,
            False,
            False,
            False,
            False,
            None,
            "release",
            tty=False,
            nuitka_cmd=None,
            pyodide_cmd=None,
            workloads=workloads,
        )[str(script)]

    assert entry["molt_ok"] is False
    assert entry["molt_status"] == "daemon_crash"
    assert entry["molt_failure_phase"] == "build"
    assert entry["molt_failure_status"] == "daemon_crash"
    assert entry["molt_failure_detail"] == "backend_daemon_empty_response"
    assert entry["molt_failure_returncode"] == 1
    assert entry["molt_failure_elapsed_s"] == 208.19
    assert "backend daemon returned empty response" in entry["molt_failure_message"]


def test_bench_results_records_molt_runtime_failure_contract(
    monkeypatch, tmp_path: Path
) -> None:
    script = tmp_path / "bench_runtime_failure.py"
    script.write_text("print('built then crashed')\n", encoding="utf-8")
    failure = bench_tool.MoltFailure(
        phase="run",
        status="runtime_crash",
        returncode=1,
        timed_out=False,
        elapsed_s=0.42,
        detail="molt_runtime_invalid_object_header_before_dec_ref",
        message="molt fatal: invalid object header before dec_ref",
    )

    monkeypatch.setattr(
        bench_tool, "_canonical_bench_env", lambda env: {"MOLT_EXT_ROOT": str(tmp_path)}
    )
    monkeypatch.setattr(bench_tool, "_BenchBatchBuildServer", _BatchServerStub)
    monkeypatch.setattr(
        bench_tool,
        "prepare_molt_binary",
        lambda *args, **kwargs: bench_tool.MoltBinary(
            tmp_path / "molt-bin", _TempDirStub(), 0.25, 64.0
        ),
    )
    monkeypatch.setattr(bench_tool, "measure_molt_run", lambda *args, **kwargs: failure)

    with _admitted_workloads([str(script)]) as workloads:
        entry = bench_tool.bench_results(
            [str(script)],
            1,
            0,
            False,
            False,
            False,
            False,
            False,
            False,
            None,
            "release",
            tty=False,
            nuitka_cmd=None,
            pyodide_cmd=None,
            workloads=workloads,
        )[str(script)]

    assert entry["molt_ok"] is False
    assert entry["molt_status"] == "runtime_crash"
    assert entry["molt_failure_phase"] == "run"
    assert entry["molt_failure_detail"] == (
        "molt_runtime_invalid_object_header_before_dec_ref"
    )
    assert entry["molt_failure_returncode"] == 1
    assert entry["molt_failure_elapsed_s"] == 0.42
    assert "invalid object header before dec_ref" in entry["molt_failure_message"]


def test_bench_main_writes_summary_and_failure_detail_sidecars(
    monkeypatch, tmp_path: Path
) -> None:
    script = tmp_path / "bench_daemon_failure.py"
    script.write_text("print('not reached')\n", encoding="utf-8")
    out_json = tmp_path / "results.json"
    summary = tmp_path / "summary.md"

    failure = {
        "phase": "build",
        "status": "daemon_crash",
        "detail": "backend_daemon_empty_response",
        "message": "Backend daemon compile failed: backend daemon returned empty response",
        "returncode": 1,
        "timed_out": False,
        "elapsed_s": 208.19,
        "signal": None,
        "guard_violation": None,
        "orphaned_process_groups": [],
        "log_refs": [{"kind": "stderr", "path": str(tmp_path / "molt.stderr.log")}],
    }

    monkeypatch.setattr(bench_tool, "_enable_line_buffering", lambda: None)
    monkeypatch.setattr(bench_tool, "_prune_backend_daemons", lambda env=None: None)
    monkeypatch.setattr(
        bench_tool,
        "bench_results",
        lambda *args, **kwargs: {
            script.name: {
                "molt_status": "daemon_crash",
                "molt_run_status": "daemon_crash",
                "molt_ok": False,
                "molt_time_s": None,
                "cpython_time_s": None,
                "molt_cpython_ratio": None,
                "molt_failure": failure,
                "molt_output_parity": {"checked": False, "ok": None},
            }
        },
    )
    monkeypatch.setattr(bench_tool, "_git_rev", lambda: "deadbeef")
    monkeypatch.setattr(
        sys,
        "argv",
        [
            "tools/bench.py",
            "--no-pypy",
            "--no-codon",
            "--no-nuitka",
            "--no-pyodide",
            "--samples",
            "1",
            "--warmup",
            "0",
            "--json-out",
            str(out_json),
            "--summary-out",
            str(summary),
            "--script",
            str(script),
        ],
    )

    assert bench_tool.main() is None

    payload = json.loads(out_json.read_text(encoding="utf-8"))
    assert payload["custody_artifacts"]["summary_md"] == str(summary.resolve())
    cleanup_sidecar = Path(payload["custody_artifacts"]["backend_daemon_cleanup_jsonl"])
    assert cleanup_sidecar.name == "backend_daemon_cleanup.jsonl"
    assert cleanup_sidecar.parent.name == "memory_guard"
    details = payload["molt_failure_details"]
    assert details["total"] == 1
    assert details["records"][0]["detail"] == "backend_daemon_empty_response"
    detail_sidecar = Path(payload["custody_artifacts"]["molt_failure_details_jsonl"])
    assert detail_sidecar.exists()
    assert "backend_daemon_empty_response" in detail_sidecar.read_text(encoding="utf-8")
    summary_text = summary.read_text(encoding="utf-8")
    assert "## Custody Artifacts" in summary_text
    assert "## Molt Failure Details" in summary_text
    assert "backend_daemon_empty_response" in summary_text


def test_main_writes_json_then_exits_nonzero_on_output_parity_failure(
    monkeypatch, tmp_path: Path
) -> None:
    script = tmp_path / "bench_sample.py"
    script.write_text("print(1)\n", encoding="utf-8")
    out_json = tmp_path / "bench.json"
    writes: list[Path] = []

    monkeypatch.setattr(bench_tool, "_enable_line_buffering", lambda: None)
    monkeypatch.setattr(bench_tool, "_prune_backend_daemons", lambda env=None: None)
    monkeypatch.setattr(
        bench_tool,
        "bench_results",
        lambda *args, **kwargs: {
            script.name: {
                "molt_output_parity": {
                    "checked": True,
                    "ok": False,
                    "reason": "stdout_mismatch",
                }
            }
        },
    )
    monkeypatch.setattr(bench_tool, "_git_rev", lambda: "deadbeef")
    monkeypatch.setattr(
        bench_tool,
        "write_json",
        lambda path, payload, *, validate_inputs=None: (
            validate_inputs() if validate_inputs is not None else None,
            writes.append(path),
        ),
    )
    monkeypatch.setattr(
        sys,
        "argv",
        [
            "tools/bench.py",
            "--no-pypy",
            "--no-codon",
            "--no-nuitka",
            "--no-pyodide",
            "--samples",
            "1",
            "--warmup",
            "0",
            "--json-out",
            str(out_json),
            "--update-baseline",
            "--baseline",
            str(tmp_path / "baseline.json"),
            "--script",
            str(script),
        ],
    )

    try:
        bench_tool.main()
    except SystemExit as exc:
        assert exc.code == 1
    else:
        raise AssertionError("expected output parity failure to exit nonzero")

    assert writes == [out_json]


def test_benchmark_run_missing_child_clock_is_not_timing_evidence(
    monkeypatch, tmp_path
):
    completed = _guarded_result(["probe"], 0, "out", "")
    completed.elapsed_s = 9.0
    completed.child_elapsed_s = None
    monkeypatch.setattr(
        bench_tool.harness_memory_guard,
        "guarded_completed_process",
        lambda *args, **kwargs: completed,
    )
    result = bench_tool.measure_molt_run(tmp_path / "probe")
    assert isinstance(result, bench_tool.MoltFailure)
    assert result.elapsed_s is None


def test_batch_benchmark_build_preserves_explicit_oracle_minor(tmp_path):
    params = bench_tool._molt_build_params(
        script="probe.py",
        out_dir=tmp_path,
        build_profile="release",
        extra_args=["--python-version", "3.14"],
        env={},
    )
    assert params["python_version"] == "3.14"


@pytest.mark.parametrize("target", ["native", "wasm"])
@pytest.mark.parametrize(
    "args", [["--capabilities", "fs.read"], ["--capabilities=fs.read"]]
)
def test_benchmark_build_request_preserves_declared_capabilities(
    tmp_path, target, args
):
    params = bench_tool._molt_build_params(
        script="probe.py",
        out_dir=tmp_path,
        build_profile="release",
        extra_args=args,
        env={},
        build_target=target,
    )
    assert params["capabilities"] == "fs.read"
    assert params["target"] == target
    assert params["trusted"] is (target == "native")


def test_benchmark_build_request_rejects_missing_capabilities_value(tmp_path):
    with pytest.raises(ValueError, match="--capabilities requires a value"):
        bench_tool._molt_build_params(
            script="probe.py",
            out_dir=tmp_path,
            build_profile="release",
            extra_args=["--capabilities"],
            env={},
        )


@pytest.mark.parametrize("target", ["native", "wasm"])
@pytest.mark.parametrize("route", ["direct", "batch"])
@pytest.mark.parametrize("explicit_stdlib", [False, True])
def test_benchmark_project_request_reaches_public_and_batch_consumers(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    target: str,
    route: str,
    explicit_stdlib: bool,
) -> None:
    from molt.cli import entrypoint
    from molt.cli.build_request import BuildRequest, build_request_from_payload
    from molt.compilation_target import target_name

    controller = tmp_path / "controller"
    project = tmp_path / "sealed-project"
    controller.mkdir()
    project.mkdir()
    (controller / "pyproject.toml").write_text(
        '[tool.molt.build]\nstdlib-profile="micro"\n', encoding="utf-8"
    )
    (project / "pyproject.toml").write_text(
        '[tool.molt.build]\nstdlib-profile="full"\n'
        'lib-paths=["recipe-lib"]\ninclude-modules=["json"]\n'
        'capabilities="fs.read"\nprofile="dev"\ncache=false\n'
        f'target="{"wasm" if target == "native" else "native"}"\n'
        f"trusted={str(target == 'wasm').lower()}\n"
        f"linked={str(target == 'native').lower()}\n"
        f"require-linked={str(target == 'native').lower()}\n",
        encoding="utf-8",
    )
    (project / "probe.py").write_text("print(1)\n", encoding="utf-8")
    observed: list[BuildRequest] = []
    monkeypatch.setattr(bench_tool, "REPO_ROOT", controller)
    monkeypatch.setattr(bench_tool, "_prune_backend_daemons", lambda env: None)
    monkeypatch.setattr(
        bench_tool,
        "_canonical_bench_env",
        lambda env: {
            "MOLT_EXT_ROOT": str(tmp_path),
            "MOLT_PROJECT_ROOT": str(controller),
        },
    )

    class Batch:
        def request_build(
            self,
            params: dict[str, object],
            *,
            env_overrides: Mapping[str, str],
            timeout_s: float,
            source_cwd: Path | None,
        ) -> dict[str, object]:
            assert source_cwd == project
            assert env_overrides["MOLT_PROJECT_ROOT"] == str(project)
            observed.append(build_request_from_payload(params))
            return {"ok": False, "returncode": 2, "stderr": "observation only"}

    def record_public(
        command: list[str],
        *,
        prefix: str,
        env: Mapping[str, str],
        cwd: Path,
        capture_output: bool,
        text: bool,
        timeout: float,
        limits: bench_tool.harness_memory_guard.HarnessMemoryLimits,
    ) -> bench_tool.harness_memory_guard.GuardedCompletedProcess:
        assert cwd == project
        assert env["MOLT_PROJECT_ROOT"] == str(project)
        with monkeypatch.context() as child:
            child.setenv("MOLT_PROJECT_ROOT", str(project))
            child.delenv("MOLT_STDLIB_PROFILE", raising=False)
            child.setattr(sys, "argv", ["molt", *command[3:]])
            assert (
                entrypoint.main(build_fn=lambda request: observed.append(request) or 0)
                == 0
            )
        return _guarded_result(command, 2, "", "observation only")

    monkeypatch.setattr(
        bench_tool.harness_memory_guard, "guarded_completed_process", record_public
    )
    extra = ["--backend", "cranelift" if target == "native" else "llvm"]
    if explicit_stdlib:
        extra += ["--stdlib-profile=micro"]
    result = bench_tool.prepare_molt_binary(
        "probe.py",
        extra_args=extra,
        env={},
        build_target=target,
        source_cwd=project,
        batch_server=Batch() if route == "batch" else None,
    )
    assert isinstance(result, bench_tool.MoltFailure)
    assert len(observed) == 1
    request = observed[0]
    assert request.file_path == str(project / "probe.py")
    assert request.stdlib_profile == ("micro" if explicit_stdlib else "full")
    assert request.build_config["stdlib-profile"] == "full"
    assert request.lib_paths == ["recipe-lib"]
    assert request.include_modules == ("json",)
    assert request.capabilities == "fs.read"
    assert request.profile == "release" and request.cache
    assert request.trusted is (target == "native")
    assert request.linked is (target == "wasm")
    assert request.require_linked is (target == "wasm")
    assert target_name(request.target) == target


def test_benchmark_preserves_instruction_program_project_root(tmp_path: Path) -> None:
    (tmp_path / "pyproject.toml").write_text(
        '[tool.molt.build]\nstdlib-profile="full"\n', encoding="utf-8"
    )
    params = bench_tool._molt_build_params(
        script=str(tmp_path / "generated.py"),
        out_dir=tmp_path / "out",
        build_profile="release",
        extra_args=[],
        env={"MOLT_PROJECT_ROOT": str(tmp_path), "MOLT_STDLIB_PROFILE": "micro"},
    )
    # The existing public precedence is flag > environment > project config.
    assert params["stdlib_profile"] == "micro"
    assert params["build_config"] == {"stdlib-profile": "full"}


def test_batch_server_launch_ignores_foreign_project_override(tmp_path: Path) -> None:
    foreign = tmp_path / "foreign"
    admitted = tmp_path / "admitted"
    foreign.mkdir()
    admitted.mkdir()
    # The real CLI refuses this before entering its batch RPC loop if the
    # guard's launch mapping still selects the controller's ambient project.
    (foreign / "pyproject.toml").write_text(
        "[tool.molt.build]\nfallback=true\n", encoding="utf-8"
    )
    env = bench_tool._canonical_bench_env().updated({"MOLT_PROJECT_ROOT": str(foreign)})
    server = bench_tool._BenchBatchBuildServer(env)
    try:
        client = server.start(admitted)
        response = client.request("ping", params={}, env_overrides={}, timeout=10.0)
        assert response["pong"] is True
        assert client._guard_context.env["MOLT_PROJECT_ROOT"] == str(admitted)
        # The lane context remains stable for the single suite sentinel.
        assert server._guard_context.env["MOLT_PROJECT_ROOT"] == str(foreign)
    finally:
        server.close(force=True)


@pytest.mark.parametrize("route", ["direct", "batch"])
@pytest.mark.parametrize("config", ["[tool.molt.build]\nlib-paths=7\n", "tool=7\n"])
def test_benchmark_malformed_config_is_retained_cell_failure(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    route: str,
    config: str,
) -> None:
    (tmp_path / "pyproject.toml").write_text(config, encoding="utf-8")
    monkeypatch.setattr(
        bench_tool, "_canonical_bench_env", lambda env: {"MOLT_EXT_ROOT": str(tmp_path)}
    )
    monkeypatch.setattr(bench_tool, "_prune_backend_daemons", lambda env: None)
    result = bench_tool.prepare_molt_binary(
        "probe.py",
        env={},
        source_cwd=tmp_path,
        batch_server=object() if route == "batch" else None,
    )
    assert isinstance(result, bench_tool.MoltFailure)
    assert result.detail == "build_request_invalid" and result.returncode == 2
    assert result.stderr


@pytest.mark.parametrize("field", ["output", "linked-output", "emit", "emit-ir"])
@pytest.mark.parametrize("route", ["direct", "batch"])
def test_benchmark_config_output_redirect_refused_before_launch(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    field: str,
    route: str,
) -> None:
    value = "obj" if field == "emit" else str(tmp_path / "escaped")
    (tmp_path / "pyproject.toml").write_text(
        f'[tool.molt.build]\n{field}="{value}"\n', encoding="utf-8"
    )
    monkeypatch.setattr(
        bench_tool, "_canonical_bench_env", lambda env: {"MOLT_EXT_ROOT": str(tmp_path)}
    )
    monkeypatch.setattr(bench_tool, "_prune_backend_daemons", lambda env: None)

    def forbidden(*args: object, **kwargs: object) -> None:
        pytest.fail("redirected build reached a process boundary")

    class Batch:
        request_build = forbidden

    monkeypatch.setattr(
        bench_tool.harness_memory_guard, "guarded_completed_process", forbidden
    )
    result = bench_tool.prepare_molt_binary(
        "probe.py",
        env={},
        source_cwd=tmp_path,
        batch_server=Batch() if route == "batch" else None,
    )
    assert isinstance(result, bench_tool.MoltFailure)
    assert result.detail == "build_request_invalid"
    assert "cannot configure" in result.stderr
    assert not (tmp_path / "escaped").exists()


def test_failed_baseline_diagnostics_precede_missing_clock(monkeypatch, capsys):
    completed = _guarded_result(["probe"], 124, "", "deadline expired")
    completed.elapsed_s = 12.0
    completed.child_elapsed_s = None
    monkeypatch.setattr(
        bench_tool.harness_memory_guard,
        "guarded_completed_process",
        lambda *args, **kwargs: completed,
    )
    failure = bench_tool.measure_runtime(["probe"])
    assert isinstance(failure, bench_tool.MoltFailure)
    assert failure.phase == "run"
    assert failure.returncode == 124
    assert failure.stderr == "deadline expired"
    assert failure.elapsed_s is None
    assert "execution clock" not in failure.stderr
    diagnostic = capsys.readouterr().err
    assert "deadline expired" in diagnostic
    assert "execution clock" not in diagnostic


@pytest.mark.parametrize("clock", [True, -0.1, float("nan"), float("inf")])
def test_successful_benchmark_invalid_clock_is_not_sample(monkeypatch, tmp_path, clock):
    completed = _guarded_result(["probe"], 0, "out", "")
    completed.child_elapsed_s = clock
    completed.elapsed_s = 12.0
    monkeypatch.setattr(
        bench_tool.harness_memory_guard,
        "guarded_completed_process",
        lambda *args, **kwargs: completed,
    )
    for failure in (
        bench_tool.measure_molt_run(tmp_path / "probe"),
        bench_tool.measure_runtime(["probe"]),
    ):
        assert isinstance(failure, bench_tool.MoltFailure)
        assert failure.status == "runtime_failed"
        assert failure.returncode == 0
        assert failure.elapsed_s is None
        assert failure.stdout == "out"
        assert failure.stderr == ""
        assert failure.detail == "measurement_evidence_missing"
        assert "execution clock" in failure.message


def test_bench_env_shares_the_warm_target_unless_a_session_is_pinned(
    tmp_path: Path, scratch_bench_checkout: Path
) -> None:
    """A bench run must not build cold into a per-process target (HF-144).

    Unpinned runs reuse their checkout's stable target, which no other
    checkout shares (HF-45); a pinned session gets its own target inside it.
    """
    ext_root = tmp_path / "ext-root"
    checkout_target = (
        ext_root.resolve()
        / "target"
        / "checkouts"
        / molt_dx.checkout_component(scratch_bench_checkout)
    )
    shared = bench_tool._canonical_bench_env({"MOLT_EXT_ROOT": str(ext_root)})
    assert Path(shared["CARGO_TARGET_DIR"]) == checkout_target
    repeated = bench_tool._canonical_bench_env({"MOLT_EXT_ROOT": str(ext_root)})
    assert repeated["CARGO_TARGET_DIR"] == shared["CARGO_TARGET_DIR"]

    pinned = bench_tool._canonical_bench_env(
        {"MOLT_EXT_ROOT": str(ext_root), "MOLT_SESSION_ID": "lane-a"}
    )
    assert Path(pinned["CARGO_TARGET_DIR"]) == checkout_target / "sessions" / "lane-a"


@pytest.fixture
def source_only_bench_checkout(monkeypatch, tmp_path):
    from tests.test_dx_run_context import (
        _clear_run_context_env,
        _github_actions_custody_env,
    )

    source = tmp_path / "runner-work/molt/molt"
    source.mkdir(parents=True)
    sha = "c" * 40
    facts = _github_actions_custody_env(source, tmp_path / "runner-temp", sha=sha)
    _clear_run_context_env(monkeypatch)
    for key in (
        "MOLT_BENCH_TMP_ROOT",
        "MOLT_GUARD_PROFILE_LOG",
        "MOLT_BENCH_DAEMON_CLEANUP_LOG",
    ):
        monkeypatch.delenv(key, raising=False)
    for key, value in facts.items():
        monkeypatch.setenv(key, value)
    monkeypatch.setattr(molt_dx, "git_checkout_head", lambda _root: sha)
    monkeypatch.setattr(bench_tool, "REPO_ROOT", source)
    monkeypatch.setattr(bench_tool, "BENCH_RESULTS_DIR", source / "bench/results")
    monkeypatch.setattr(
        bench_tool, "DEFAULT_BASELINE_PATH", source / "bench/results/baseline.json"
    )
    return source, tmp_path / "runner-temp/molt-custody"


def test_bench_environment_does_not_create_reports(source_only_bench_checkout):
    source, custody = source_only_bench_checkout
    env = bench_tool._canonical_bench_env()
    assert Path(env["MOLT_EXT_ROOT"]) == custody
    assert not (source / "bench").exists()
    assert not (custody / "bench/results").exists()


def test_default_reports_use_admitted_unique_run_directories(
    monkeypatch, source_only_bench_checkout
):
    source, custody = source_only_bench_checkout
    script = source / "ordinary.py"
    script.write_text("print(1)\n", encoding="utf-8")
    baseline = source / "bench/results/baseline.json"
    baseline.parent.mkdir(parents=True)
    baseline_bytes = b'{"benchmarks": {}}\n'
    baseline.write_bytes(baseline_bytes)
    artifact_dirs = []
    comparisons = []
    monkeypatch.setattr(bench_tool, "_enable_line_buffering", lambda: None)
    monkeypatch.setattr(bench_tool, "_git_rev", lambda: "fixture")
    monkeypatch.setattr(bench_tool, "_prune_backend_daemons", lambda env: None)

    def measured(*args, **kwargs):
        artifact_dirs.append(kwargs["artifact_root"])
        return {}

    def compare(payload, prior, threshold):
        comparisons.append(prior)
        return []

    monkeypatch.setattr(bench_tool, "bench_results", measured)
    monkeypatch.setattr(bench_tool, "compare_baseline", compare)
    monkeypatch.setattr(
        sys, "argv", ["bench.py", "--script", str(script), "--baseline", str(baseline)]
    )
    bench_tool.main()
    bench_tool.main()
    assert len(set(artifact_dirs)) == 2
    for directory in artifact_dirs:
        assert directory.parent == custody / "bench/results"
        payload = json.loads((directory / "bench.json").read_text(encoding="utf-8"))
        artifacts = payload["custody_artifacts"]
        assert Path(artifacts["summary_md"]).parent == directory
        assert (
            Path(artifacts["backend_daemon_cleanup_jsonl"]).parent.parent == directory
        )
    assert comparisons == [{"benchmarks": {}}, {"benchmarks": {}}]
    assert baseline.read_bytes() == baseline_bytes
    assert sorted(path.name for path in baseline.parent.iterdir()) == ["baseline.json"]


@pytest.mark.parametrize(
    "destination", ["json", "summary", "baseline", "default-baseline"]
)
def test_source_only_report_writes_refuse_before_payload(
    monkeypatch, source_only_bench_checkout, destination
):
    source, custody = source_only_bench_checkout
    script = source / "ordinary.py"
    script.write_text("print(1)\n", encoding="utf-8")
    forbidden = source / "forbidden/output.json"
    args = ["bench.py", "--script", str(script)]
    if destination == "json":
        args += ["--json-out", str(forbidden)]
    elif destination == "summary":
        args += ["--summary-out", str(forbidden)]
    else:
        args += ["--update-baseline"]
        if destination == "baseline":
            args += ["--baseline", str(forbidden)]

    def no_payload(*args, **kwargs):
        pytest.fail("source-only destination must refuse before cleanup or measurement")

    monkeypatch.setattr(bench_tool, "_prune_backend_daemons", no_payload)
    monkeypatch.setattr(bench_tool, "bench_results", no_payload)
    monkeypatch.setattr(sys, "argv", args)
    with pytest.raises(
        molt_dx.DxConfigError, match="source-only checkout cannot own benchmark"
    ):
        bench_tool.main()
    assert not forbidden.parent.exists()
    assert not (source / "bench").exists()
    assert not (custody / "bench/results").exists()


def test_explicit_report_and_baseline_outputs_remain_supported(
    monkeypatch, source_only_bench_checkout
):
    source, custody = source_only_bench_checkout
    script = source / "ordinary.py"
    script.write_text("print(1)\n", encoding="utf-8")
    report = custody / "custom/report.json"
    summary = custody / "summaries/selected.md"
    baseline = custody / "baselines/selected.json"
    monkeypatch.setattr(bench_tool, "_enable_line_buffering", lambda: None)
    monkeypatch.setattr(bench_tool, "_git_rev", lambda: "fixture")
    monkeypatch.setattr(bench_tool, "_prune_backend_daemons", lambda env: None)
    monkeypatch.setattr(bench_tool, "bench_results", lambda *args, **kwargs: {})
    monkeypatch.setattr(
        sys,
        "argv",
        [
            "bench.py",
            "--script",
            str(script),
            "--json-out",
            str(report),
            "--summary-out",
            str(summary),
            "--update-baseline",
            "--baseline",
            str(baseline),
        ],
    )
    bench_tool.main()
    assert report.is_file() and summary.is_file()
    assert json.loads(baseline.read_text(encoding="utf-8")) == json.loads(
        report.read_text(encoding="utf-8")
    )
    assert not (source / "bench").exists()


def _symlink_bench_destination(link: Path, target: Path, *, directory=False):
    link.parent.mkdir(parents=True, exist_ok=True)
    try:
        link.symlink_to(target, target_is_directory=directory)
    except (OSError, NotImplementedError) as exc:
        pytest.skip(f"real symlink creation is unavailable: {exc}")


def _direct_bench_results(artifact_root):
    with _admitted_workloads([]) as workloads:
        return bench_tool.bench_results(
            [],
            1,
            0,
            False,
            True,
            False,
            False,
            False,
            False,
            None,
            "release",
            tty=False,
            nuitka_cmd=None,
            pyodide_cmd=None,
            artifact_root=artifact_root,
            workloads=workloads,
        )


@pytest.mark.parametrize(
    "key",
    [
        "MOLT_BENCH_TMP_ROOT",
        "MOLT_GUARD_PROFILE_LOG",
        "MOLT_BENCH_DAEMON_CLEANUP_LOG",
    ],
)
@pytest.mark.parametrize("symlink", [False, True])
def test_inherited_bench_writes_refuse_before_directory_creation(
    monkeypatch, source_only_bench_checkout, tmp_path, key, symlink
):
    source, custody = source_only_bench_checkout
    target = (
        source
        / "forbidden"
        / ("scratch" if key == "MOLT_BENCH_TMP_ROOT" else "log.jsonl")
    )
    selected = target
    if symlink:
        selected = tmp_path / "selected-output"
        _symlink_bench_destination(
            selected, target, directory=key == "MOLT_BENCH_TMP_ROOT"
        )
    monkeypatch.setenv(key, str(selected))
    with pytest.raises(molt_dx.DxConfigError, match=key):
        bench_tool._canonical_bench_env()
    assert not target.parent.exists()
    assert not custody.exists()


def test_explicit_external_bench_scratch_is_admitted(
    monkeypatch, source_only_bench_checkout, tmp_path
):
    source, _custody = source_only_bench_checkout
    scratch = tmp_path / "explicit-scratch"
    monkeypatch.setenv("MOLT_BENCH_TMP_ROOT", str(scratch))
    env = bench_tool._canonical_bench_env()
    assert env["MOLT_BENCH_TMP_ROOT"] == str(scratch)
    assert scratch.is_dir()
    assert not (source / "bench").exists()


@pytest.mark.parametrize(
    "relative",
    [
        "report_molt_failure_details.jsonl",
        "report_summary.md",
        "memory_guard",
        "memory_guard/commands.jsonl",
        "memory_guard/bench_sentinel.jsonl",
        "memory_guard/backend_daemon_cleanup.jsonl",
    ],
)
def test_report_sidecar_symlinks_refuse_before_payload(
    monkeypatch, source_only_bench_checkout, tmp_path, relative
):
    source, _custody = source_only_bench_checkout
    script = source / "ordinary.py"
    script.write_text("print(1)\n", encoding="utf-8")
    reports = tmp_path / "external-reports"
    destination = source / "forbidden" / "destination"
    _symlink_bench_destination(
        reports / relative, destination, directory=relative == "memory_guard"
    )

    def no_payload(*args, **kwargs):
        pytest.fail("a derived source-only destination reached cleanup or measurement")

    monkeypatch.setattr(bench_tool, "_prune_backend_daemons", no_payload)
    monkeypatch.setattr(bench_tool, "bench_results", no_payload)
    monkeypatch.setattr(
        sys,
        "argv",
        [
            "bench.py",
            "--script",
            str(script),
            "--json-out",
            str(reports / "report.json"),
        ],
    )
    with pytest.raises(
        molt_dx.DxConfigError, match="source-only checkout cannot own benchmark"
    ):
        bench_tool.main()
    assert not destination.parent.exists()
    assert not (reports / "report.json").exists()


@pytest.mark.parametrize(
    "relative",
    [
        None,
        "memory_guard",
        "memory_guard/commands.jsonl",
        "memory_guard/bench_sentinel.jsonl",
        "memory_guard/backend_daemon_cleanup.jsonl",
    ],
)
def test_direct_bench_artifact_destinations_refuse_before_probe(
    monkeypatch, source_only_bench_checkout, tmp_path, relative
):
    source, custody = source_only_bench_checkout
    forbidden = source / "forbidden"
    artifact_root = forbidden
    if relative is not None:
        artifact_root = tmp_path / "external-direct"
        _symlink_bench_destination(
            artifact_root / relative, forbidden, directory=relative == "memory_guard"
        )

    def no_probe(*args, **kwargs):
        pytest.fail("direct API performed discovery or launch before path admission")

    monkeypatch.setattr(bench_tool, "_pypy_command", no_probe)
    monkeypatch.setattr(bench_tool, "_BenchBatchBuildServer", no_probe)
    monkeypatch.setattr(
        bench_tool.harness_memory_guard, "repo_process_sentinel", no_probe
    )
    with pytest.raises(
        molt_dx.DxConfigError, match="source-only checkout cannot own benchmark"
    ):
        _direct_bench_results(artifact_root)
    assert not forbidden.exists()
    assert not custody.exists()


def test_actual_external_diagnostic_paths_are_reported_and_reused(
    monkeypatch, source_only_bench_checkout, tmp_path
):
    source, _custody = source_only_bench_checkout
    script = source / "ordinary.py"
    script.write_text("print(1)\n", encoding="utf-8")
    reports = tmp_path / "reports"
    profile = tmp_path / "diagnostics" / "actual-profile.jsonl"
    cleanup = tmp_path / "diagnostics" / "actual-cleanup.jsonl"
    monkeypatch.setenv("MOLT_GUARD_PROFILE_LOG", str(profile))
    monkeypatch.setenv("MOLT_BENCH_DAEMON_CLEANUP_LOG", str(cleanup))
    seen = []
    monkeypatch.setattr(bench_tool, "_enable_line_buffering", lambda: None)
    monkeypatch.setattr(bench_tool, "_git_rev", lambda: "fixture")
    monkeypatch.setattr(
        bench_tool, "_prune_backend_daemons", lambda env: seen.append(dict(env))
    )
    monkeypatch.setattr(bench_tool, "bench_results", lambda *args, **kwargs: {})
    monkeypatch.setattr(
        sys,
        "argv",
        [
            "bench.py",
            "--script",
            str(script),
            "--json-out",
            str(reports / "report.json"),
        ],
    )
    bench_tool.main()
    artifacts = json.loads((reports / "report.json").read_text(encoding="utf-8"))[
        "custody_artifacts"
    ]
    assert artifacts["harness_command_profile_jsonl"] == str(profile)
    assert artifacts["backend_daemon_cleanup_jsonl"] == str(cleanup)
    assert seen[0]["MOLT_GUARD_PROFILE_LOG"] == str(profile)
    assert seen[0]["MOLT_BENCH_DAEMON_CLEANUP_LOG"] == str(cleanup)
    assert not (reports / "memory_guard/commands.jsonl").exists()
    assert not (source / "bench").exists()


@pytest.mark.parametrize("backend", ["codon", "nuitka"])
def test_external_backend_build_directory_refuses_source_symlink(
    monkeypatch, source_only_bench_checkout, tmp_path, backend
):
    source, _custody = source_only_bench_checkout
    env = bench_tool._canonical_bench_env()
    build_root = tmp_path / "external-build"
    target = source / "forbidden-build"
    _symlink_bench_destination(build_root, target, directory=True)
    install_module_view(
        monkeypatch,
        "shutil",
        bench_tool.shutil,
        bench_tool,
        which=lambda _name: "/admitted/codon",
    )
    monkeypatch.setattr(
        bench_tool,
        "_run_cmd",
        lambda *a, **kw: pytest.fail("build started before destination admission"),
    )
    with pytest.raises(molt_dx.DxConfigError, match="build directory"):
        if backend == "codon":
            bench_tool._prepare_codon_runner(
                source / "ordinary.py", build_root, env, tty=False, limits=None
            )
        else:
            bench_tool._prepare_nuitka_runner(
                source / "ordinary.py",
                build_root,
                env,
                tty=False,
                nuitka_cmd=["nuitka"],
                limits=None,
            )
    assert not target.exists()


def test_direct_bench_reuses_external_diagnostics_and_scratch_for_backends(
    monkeypatch, source_only_bench_checkout, tmp_path
):
    import contextlib

    source, _custody = source_only_bench_checkout
    scratch = tmp_path / "scratch"
    artifact_root = tmp_path / "direct-artifacts"
    profile = tmp_path / "profile.jsonl"
    monkeypatch.setenv("MOLT_BENCH_TMP_ROOT", str(scratch))
    monkeypatch.setenv("MOLT_GUARD_PROFILE_LOG", str(profile))
    events = []

    @contextlib.contextmanager
    def sentinel(**kwargs):
        events.append(("sentinel", kwargs["artifact_root"]))
        yield

    class Batch:
        def __init__(
            self,
            env: Mapping[str, str],
            *,
            borrowed_sentinel: bench_tool.harness_memory_guard.RepoProcessMemorySentinel
            | None = None,
        ) -> None:
            events.append(("batch", dict(env)))

        def close(self):
            events.append(("closed",))

    script = source / "ordinary.py"
    script.write_text("print(1)\n", encoding="utf-8")

    def measured(*args, **kwargs):
        events.append(("roots", kwargs["codon_root"], kwargs["nuitka_root"]))
        return {}

    monkeypatch.setattr(
        bench_tool.harness_memory_guard, "repo_process_sentinel", sentinel
    )
    monkeypatch.setattr(bench_tool, "_BenchBatchBuildServer", Batch)
    monkeypatch.setattr(bench_tool, "_bench_one", measured)
    with _admitted_workloads([str(script)]) as workloads:
        assert (
            bench_tool.bench_results(
                [str(script)],
                1,
                0,
                False,
                False,
                False,
                False,
                False,
                False,
                None,
                "release",
                tty=False,
                nuitka_cmd=None,
                pyodide_cmd=None,
                artifact_root=artifact_root,
                workloads=workloads,
            )
            == {}
        )
    assert events[0] == ("sentinel", artifact_root)
    assert events[1][1]["MOLT_GUARD_PROFILE_LOG"] == str(profile)
    assert events[1][1]["MOLT_BENCH_DAEMON_CLEANUP_LOG"] == str(
        artifact_root / "memory_guard/backend_daemon_cleanup.jsonl"
    )
    assert events[2] == ("roots", scratch / "codon", scratch / "nuitka")
    assert events[3] == ("closed",)
    assert not (source / "bench").exists()


@pytest.mark.parametrize("backend", ["codon", "nuitka"])
def test_external_backend_outputs_do_not_reuse_nested_symlinks(
    monkeypatch, source_only_bench_checkout, tmp_path, backend
):
    source, _custody = source_only_bench_checkout
    env = bench_tool._canonical_bench_env()
    build_root = tmp_path / "external-build"
    old_module = build_root / f"bench_{backend}_ordinary"
    protected = source / "protected-source"
    protected.mkdir()
    sentinel = protected / "untouched.txt"
    sentinel.write_bytes(b"original source")
    for name in ("ordinary.build", "ordinary.dist", "ordinary.onefile-build"):
        _symlink_bench_destination(old_module / name, protected, directory=True)
    _symlink_bench_destination(old_module / f"bench_{backend}_ordinary", sentinel)
    selected = []
    install_module_view(
        monkeypatch,
        "shutil",
        bench_tool.shutil,
        bench_tool,
        which=lambda _name: "/admitted/codon",
    )

    def compile_at_selected_output(command, **kwargs):
        if backend == "codon":
            output = Path(command[command.index("-o") + 1])
            directory = output.parent
        else:
            directory = Path(command[command.index("--output-dir") + 1])
            output = directory / "ordinary.exe"
        assert directory.parent == build_root
        assert directory != old_module
        assert list(directory.iterdir()) == []
        selected.append(directory)
        output.write_bytes(b"independent compiler artifact")
        output.chmod(0o755)
        return subprocess.CompletedProcess(command, 0, "", "")

    monkeypatch.setattr(bench_tool, "_run_cmd", compile_at_selected_output)
    for _ in range(2):
        if backend == "codon":
            runner = bench_tool._prepare_codon_runner(
                source / "ordinary.py", build_root, env, tty=False, limits=None
            )
        else:
            runner = bench_tool._prepare_nuitka_runner(
                source / "ordinary.py",
                build_root,
                env,
                tty=False,
                nuitka_cmd=["nuitka"],
                limits=None,
            )
        assert runner is not None
        assert Path(runner.cmd[-1]).parent == selected[-1]
        assert runner.temp_dir is not None
        runner.temp_dir.cleanup()
        assert not selected[-1].exists()
    assert len(set(selected)) == 2
    assert sentinel.read_bytes() == b"original source"
    assert sorted(path.name for path in protected.iterdir()) == ["untouched.txt"]


@pytest.mark.parametrize("backend", ["codon", "nuitka"])
@pytest.mark.parametrize("failure", ["returncode", "missing-binary", "exception"])
def test_external_backend_failed_build_releases_actual_scratch(
    monkeypatch, source_only_bench_checkout, tmp_path, backend, failure
):
    source, _custody = source_only_bench_checkout
    env = bench_tool._canonical_bench_env()
    root = tmp_path / "builds"
    original = RuntimeError("independent compiler I/O failure")
    selected = []
    install_module_view(
        monkeypatch,
        "shutil",
        bench_tool.shutil,
        bench_tool,
        which=lambda _name: "/admitted/codon",
    )

    def fail_build(command, **kwargs):
        directory = (
            Path(command[command.index("-o") + 1]).parent
            if backend == "codon"
            else Path(command[command.index("--output-dir") + 1])
        )
        selected.append(directory)
        assert directory.is_dir()
        (directory / "partial-build").write_bytes(b"partial")
        if failure == "exception":
            raise original
        return subprocess.CompletedProcess(
            command, 1 if failure == "returncode" else 0, "", ""
        )

    monkeypatch.setattr(bench_tool, "_run_cmd", fail_build)

    def prepare():
        if backend == "codon":
            return bench_tool._prepare_codon_runner(
                source / "ordinary.py", root, env, tty=False, limits=None
            )
        return bench_tool._prepare_nuitka_runner(
            source / "ordinary.py",
            root,
            env,
            tty=False,
            nuitka_cmd=["nuitka"],
            limits=None,
        )

    if failure == "exception":
        with pytest.raises(RuntimeError) as caught:
            prepare()
        assert caught.value is original
    else:
        assert prepare() is None
    assert len(selected) == 1 and not selected[0].exists()
    assert list(root.iterdir()) == []


@pytest.mark.parametrize("backend", ["codon", "nuitka"])
@pytest.mark.parametrize("outcome", ["success", "sample-failure", "exception"])
def test_actual_backend_sampler_releases_scratch_on_every_exit(
    monkeypatch, source_only_bench_checkout, tmp_path, backend, outcome
):
    import contextlib

    source, _custody = source_only_bench_checkout
    scratch = tmp_path / "scratch"
    monkeypatch.setenv("MOLT_BENCH_TMP_ROOT", str(scratch))
    install_module_view(
        monkeypatch,
        "shutil",
        bench_tool.shutil,
        bench_tool,
        which=lambda _name: "/admitted/codon",
    )
    monkeypatch.setattr(
        bench_tool.harness_memory_guard,
        "repo_process_sentinel",
        lambda **kw: contextlib.nullcontext(),
    )
    monkeypatch.setattr(bench_tool, "_BenchBatchBuildServer", _BatchServerStub)
    monkeypatch.setattr(
        bench_tool,
        "prepare_molt_binary",
        lambda *a, **kw: bench_tool.MoltFailure("build", "not-built", 1, False, None),
    )
    selected = []
    original = RuntimeError("independent sampler failure")

    def build(command, **kwargs):
        if backend == "codon":
            output = Path(command[command.index("-o") + 1])
        else:
            output = Path(command[command.index("--output-dir") + 1]) / "ordinary.exe"
        output.write_bytes(b"independent binary")
        output.chmod(0o755)
        selected.append(output.parent)
        return subprocess.CompletedProcess(command, 0, "", "")

    def sample(command, *args, **kwargs):
        assert Path(command[-1]).parent == selected[-1]
        assert selected[-1].is_dir()
        if outcome == "exception":
            raise original
        if outcome == "sample-failure":
            # The observer's own failure classification, as a nonzero child
            # exit produces it; samplers never see an untyped result.
            return bench_tool._classified_molt_failure(
                phase="run",
                returncode=1,
                stderr="independent sampler failure\n",
                elapsed_s=0.1,
                default_status="runtime_failed",
            )
        return bench_tool.RunSample(1.0, "", "")

    monkeypatch.setattr(bench_tool, "_run_cmd", build)
    monkeypatch.setattr(bench_tool, "measure_runtime", sample)

    (source / "ordinary.py").write_text("print(1)\n", encoding="utf-8")

    def run():
        with _admitted_workloads([str(source / "ordinary.py")]) as workloads:
            return bench_tool.bench_results(
                [str(source / "ordinary.py")],
                1,
                0,
                False,
                False,
                backend == "codon",
                backend == "nuitka",
                False,
                False,
                None,
                "release",
                tty=False,
                nuitka_cmd="nuitka",
                pyodide_cmd=None,
                artifact_root=tmp_path / "reports",
                workloads=workloads,
            )

    if outcome == "exception":
        with pytest.raises(RuntimeError) as caught:
            run()
        assert caught.value is original
    else:
        run()
    assert len(selected) == 1 and not selected[0].exists()


def test_scratch_cleanup_retains_original_failure_and_exact_owner(
    monkeypatch, tmp_path
):
    from molt import temporary_artifacts

    owner = bench_tool._new_bench_temp(tmp_path, {})
    original = RuntimeError("original build failure")

    def refuse_cleanup(path, *, owning_root=None):
        assert path == Path(owner.name)
        return False, "independent cleanup failure"

    with monkeypatch.context() as scoped:
        scoped.setattr(temporary_artifacts, "delete_path", refuse_cleanup)
        with pytest.raises(RuntimeError) as caught:
            bench_tool._cleanup_bench_temp(owner, original)
        assert caught.value is original
        assert original.benchmark_temporary_directories == (owner,)
        assert any("independent cleanup failure" in note for note in original.__notes__)
        with pytest.raises(OSError) as cleanup_caught:
            bench_tool._cleanup_bench_temp(owner)
        assert cleanup_caught.value.benchmark_temporary_directories == (owner,)
    owner.cleanup()
    assert not Path(owner.name).exists()


def test_benchmark_temp_owner_refuses_replaced_allocation(tmp_path):
    from molt.temporary_artifacts import OwnedTemporaryDirectory

    owner = bench_tool._new_bench_temp(tmp_path, {})
    assert type(owner) is OwnedTemporaryDirectory
    original = Path(owner.name)
    moved = tmp_path / "retained-original"
    original.rename(moved)
    original.mkdir()
    marker = original / "foreign.txt"
    marker.write_bytes(b"other owner")
    with pytest.raises(ValueError, match="allocation changed") as caught:
        bench_tool._cleanup_bench_temp(owner)
    assert caught.value.benchmark_temporary_directories == (owner,)
    assert marker.read_bytes() == b"other owner"
    assert moved.is_dir()


@pytest.mark.parametrize("cleanup_failure", [False, True])
def test_native_build_cancellation_retains_or_closes_canonical_owner(
    monkeypatch, source_only_bench_checkout, cleanup_failure
):
    from molt import temporary_artifacts

    source, _custody = source_only_bench_checkout
    original = KeyboardInterrupt("independent native build cancellation")
    output = []
    monkeypatch.setattr(bench_tool, "_prune_backend_daemons", lambda env: None)

    def cancel(command, **kwargs):
        output.append(Path(command[command.index("--out-dir") + 1]))
        assert output[0].is_dir()
        raise original

    monkeypatch.setattr(
        bench_tool.harness_memory_guard, "guarded_completed_process", cancel
    )
    with monkeypatch.context() as scoped:
        if cleanup_failure:
            scoped.setattr(
                temporary_artifacts,
                "delete_path",
                lambda path, *, owning_root=None: (
                    False,
                    "independent deletion failure",
                ),
            )
        with pytest.raises(KeyboardInterrupt) as caught:
            bench_tool.prepare_molt_binary(str(source / "ordinary.py"))
        assert caught.value is original
        if cleanup_failure:
            (owner,) = original.benchmark_temporary_directories
            assert type(owner) is temporary_artifacts.OwnedTemporaryDirectory
            assert Path(owner.name) == output[0]
            assert output[0].is_dir()
        else:
            assert not output[0].exists()
    if cleanup_failure:
        owner.cleanup()
        assert not output[0].exists()


@pytest.mark.parametrize(
    "defect", ["missing-result", "missing-manifest", "wrong-entry", "split-mode"]
)
def test_wasm_artifact_selection_refuses_decoys_without_scanning(tmp_path, defect):
    """Only the compiler-declared linked manifest can bind the measured bytes."""
    linked = tmp_path / "selected.wasm"
    linked.write_bytes(b"\0asm\1\0\0\0")
    decoy = tmp_path / "decoy.wasm"
    decoy.write_bytes(b"\0asm\1\0\0\0")
    manifest = tmp_path / "manifest.json"
    if defect != "missing-manifest":
        manifest.write_text(
            json.dumps(
                {
                    "version": WASM_EXECUTION_MANIFEST_VERSION,
                    "launch": wasm_execution_launch(),
                    "mode": "split-runtime" if defect == "split-mode" else "linked",
                    "modules": {
                        "linked": {
                            "path": decoy.name
                            if defect == "wrong-entry"
                            else linked.name
                        }
                    },
                }
            ),
            encoding="utf-8",
        )
    payload = {
        "data": {"artifacts": {"linked_wasm": str(linked), "manifest": str(manifest)}}
    }
    if defect == "missing-result":
        payload = {"data": {"output": str(decoy)}}
    with pytest.raises((OSError, ValueError)):
        bench_tool._resolve_wasm_benchmark_output(payload)
    assert linked.is_file() and decoy.is_file()


def test_wasm_batch_build_uses_same_explicit_deployment_contract(tmp_path):
    params = bench_tool._molt_build_params(
        script="program.py",
        out_dir=tmp_path,
        build_profile="release",
        build_target="wasm",
        extra_args=["--backend", "llvm", "--python-version", "3.13"],
        env={},
    )
    assert params["target"] == "wasm"
    assert params["trusted"] is False
    assert params["linked"] is True and params["require_linked"] is True
    assert params["profile"] == "release" and params["python_version"] == "3.13"


def test_benchmark_invocation_uses_only_admitted_engine(monkeypatch, tmp_path):
    from molt import node_runtime
    from molt.temporary_artifacts import OwnedTemporaryDirectory

    image = tmp_path / "selected-node"
    image.write_bytes(b"independent selected engine")
    monkeypatch.setattr(node_runtime, "resolve_executable", lambda *a, **kw: image)
    probes = []

    def probe(command, **kwargs):
        probes.append(command)
        return subprocess.CompletedProcess(command, 0, "24.1.0\n", "")

    monkeypatch.setattr(node_runtime.process_guard, "run_completed_command", probe)
    plan = bench_tool.admit_wasm_execution({"MOLT_NODE_BIN": str(image)})
    owner = OwnedTemporaryDirectory(prefix="invocation-", dir=tmp_path)
    try:
        directory = Path(owner.name)
        capture = directory / "guest-stderr"
        capture.write_bytes(b"")
        binary = bench_tool.MoltBinary(
            directory / "app.wasm",
            owner,
            0.1,
            1.0,
            manifest_path=directory / "manifest.json",
            guest_stderr_path=capture,
        )
        for _ in range(3):
            invocation = bench_tool.molt_binary_invocation(
                binary,
                {
                    "MOLT_NODE_BIN": "/unselected/other",
                    "NODE_OPTIONS": "--not-an-admitted-flag",
                },
                execution_host=plan,
            )
            assert invocation.command == (
                str(image),
                str(REPO_ROOT / "wasm/run_wasm.js"),
                "--guest-stderr",
                str(capture),
                "--",
                str(directory / "manifest.json"),
            )
            assert invocation.execution_host is plan
            assert "NODE_OPTIONS" not in invocation.environment
        assert len(probes) == 1
        with pytest.raises(ValueError, match="requires an admitted"):
            bench_tool.molt_binary_invocation(binary, {})
    finally:
        owner.cleanup()


def test_native_invocation_does_no_node_work(monkeypatch, tmp_path):
    from molt.temporary_artifacts import OwnedTemporaryDirectory

    monkeypatch.setattr(
        bench_tool,
        "admit_node_execution",
        lambda **kw: pytest.fail("native must not admit Node"),
    )
    owner = OwnedTemporaryDirectory(prefix="native-", dir=tmp_path)
    try:
        binary = bench_tool.MoltBinary(Path(owner.name) / "native", owner, 0.1, 1.0)
        invocation = bench_tool.molt_binary_invocation(binary, {})
        assert invocation.execution_host is None
        assert invocation.command == (str(binary.path),)
    finally:
        owner.cleanup()


def test_bench_serializes_actual_profiles_without_reselecting_request(
    monkeypatch, tmp_path
):
    observation = {
        "kind": "molt-build-observation-v1",
        "compiled_with_verified": False,
        "selected_profiles": {
            "backend": "native",
            "target": "native",
            "guest_profile": "release",
            "runtime_profile": "release-output",
            "compiler_profile": "dev-fast",
        },
    }
    monkeypatch.setenv("MOLT_RELEASE_CARGO_PROFILE", "release-fast")
    entry = _bench_results_with_mocked_native_outputs(
        monkeypatch,
        tmp_path,
        cpython_outputs=[("ok", "")],
        molt_outputs=[("ok", "")],
        build_observation=observation,
    )
    assert entry["requested_profile"] == "release"
    assert entry["build_observation"] is observation
    assert (
        entry["build_observation"]["selected_profiles"]["runtime_profile"]
        == "release-output"
    )
    assert (
        entry["build_observation"]["selected_profiles"]["compiler_profile"]
        == "dev-fast"
    )
    assert entry["molt_ok"] is True


def test_baseline_and_summary_consume_observation_without_profile_inference():
    from tools.bench_reporting import render_bench_summary_markdown

    observation = {
        "kind": "molt-build-observation-v1",
        "compiled_with_verified": False,
        "selected_profiles": {
            "backend": "native",
            "target": "native",
            "guest_profile": "release",
            "runtime_profile": "release-output",
            "compiler_profile": "dev-fast",
        },
    }
    cell = {
        "workload": {
            "schema": "molt.benchmark-workload/2",
            "sealed_inputs": None,
            "entry": "sample.py",
            "entry_source": "sample.py",
            "scope": "local-python-source-closure",
            "sources": [{"path": "sample.py", "size": 9, "sha256": "c" * 64}],
            "topology_sha256": "",
            "run_args": [],
            "molt_args": [],
        },
        "requested_profile": "release",
        "build_observation": observation,
        "molt_ok": True,
        "cpython_ok": True,
        "cpython_oracle": benchmark_oracle_metadata(),
        "molt_cpython_ratio": 1.0,
    }
    payload = {
        "timing_mode": "warm_throughput",
        "samples": 3,
        "warmup": 1,
        "benchmarks": {"sample.py": cell},
    }
    assert bench_tool.compare_baseline(payload, payload, 0.15) == []
    summary = render_bench_summary_markdown(payload)
    assert "requested=`release`" in summary
    assert "runtime=release-output compiler=dev-fast" in summary
    assert "release-fast" not in summary

    legacy_cell = {
        key: value for key, value in cell.items() if key != "build_observation"
    }
    legacy = {**payload, "benchmarks": {"sample.py": legacy_cell}}
    errors = bench_tool.compare_baseline(payload, legacy, 0.15)
    assert len(errors) == 1 and "baseline selected profiles unbound" in errors[0]
    assert "observed=`unbound`" in render_bench_summary_markdown(legacy)


@pytest.mark.parametrize("mutation", ["entry", "sibling", "new-shadow"])
def test_regular_benchmark_source_drift_blocks_the_first_sample(
    monkeypatch, tmp_path, mutation
):
    script = tmp_path / "program.py"
    script.write_text(
        "import decimal\nimport sibling\nprint(sibling.VALUE)\n", encoding="utf-8"
    )
    sibling = tmp_path / "sibling.py"
    sibling.write_text("VALUE = 1\n", encoding="utf-8")
    monkeypatch.setattr(
        bench_tool, "_canonical_bench_env", lambda env: {"MOLT_EXT_ROOT": str(tmp_path)}
    )
    monkeypatch.setattr(bench_tool, "_BenchBatchBuildServer", _BatchServerStub)
    builds = []

    def build(*args, **kwargs):
        builds.append(args[0])
        if mutation == "entry":
            original = script.stat()
            script.write_bytes(script.read_bytes().replace(b"print(", b"repr( "))
            import os

            os.utime(script, ns=(original.st_atime_ns, original.st_mtime_ns))
        elif mutation == "sibling":
            sibling.write_text("VALUE = 2\n", encoding="utf-8")
        else:
            (tmp_path / "decimal.py").write_text("VALUE = 0\n", encoding="utf-8")
        return bench_tool.MoltBinary(
            tmp_path / "not-executed", _TempDirStub(), 0.1, 1.0
        )

    monkeypatch.setattr(bench_tool, "prepare_molt_binary", build)
    monkeypatch.setattr(
        bench_tool,
        "measure_molt_run",
        lambda *a, **kw: pytest.fail("changed benchmark source reached a sample"),
    )
    with pytest.raises(ValueError, match="changed"):
        with _admitted_workloads([str(script)]) as workloads:
            bench_tool.bench_results(
                [str(script)],
                1,
                0,
                False,
                False,
                False,
                False,
                False,
                False,
                None,
                "release",
                workloads=workloads,
                tty=False,
                nuitka_cmd=None,
                pyodide_cmd=None,
            )
    assert builds == [str(script)]


def test_regular_benchmark_publication_refuses_source_drift_before_replace(tmp_path):
    from tools.bench_evidence import admit_benchmark_workload
    from tools.bench_reporting import write_json

    source = tmp_path / "program.py"
    source.write_text("print(1)\n", encoding="utf-8")
    destination = tmp_path / "baseline.json"
    destination.write_bytes(b"previous exact evidence")
    unrelated = tmp_path / "unrelated.json"
    unrelated.write_bytes(b"unrelated evidence")
    with pytest.raises(ValueError, match="changed"):
        with admit_benchmark_workload(
            source, project_root=tmp_path, run_args=[], molt_args=[]
        ) as admitted:
            payload = {"benchmarks": {str(source): {"workload": admitted.record}}}
            source.write_text("print(2)\n", encoding="utf-8")
            write_json(destination, payload, validate_inputs=admitted.verify)
    assert destination.read_bytes() == b"previous exact evidence"
    assert unrelated.read_bytes() == b"unrelated evidence"
    assert sorted(p.name for p in tmp_path.iterdir()) == [
        "baseline.json",
        "program.py",
        "unrelated.json",
    ]


def test_regular_benchmark_retains_the_admitted_source_record(monkeypatch, tmp_path):
    import hashlib

    entry = _bench_results_with_mocked_native_outputs(
        monkeypatch, tmp_path, cpython_outputs=[("ok", "")], molt_outputs=[("ok", "")]
    )
    source = tmp_path / "bench_native_output.py"
    expected = source.read_bytes()
    assert entry["workload"]["entry"] == str(source)
    assert entry["workload"]["sources"] == [
        {
            "path": "bench_native_output.py",
            "size": len(expected),
            "sha256": hashlib.sha256(expected).hexdigest(),
        }
    ]
    assert entry["workload"]["run_args"] == []
    assert entry["workload"]["molt_args"] == []


@pytest.mark.parametrize("bound", [False, True])
def test_baseline_gate_refuses_disjoint_canonical_and_historical_keys(bound):
    from tests.tools.perf_scoreboard_fixtures import synthetic_workload

    current_name = "tests/benchmarks/bench.py"
    current = {
        "timing_mode": "warm_throughput",
        "samples": 3,
        "warmup": 1,
        "benchmarks": {
            current_name: {
                "workload": synthetic_workload(current_name),
                "molt_cpython_ratio": 1.0,
            }
        },
    }
    old = {"molt_cpython_ratio": 1.0}
    if bound:
        old["workload"] = synthetic_workload("bench.py")
    baseline = {**current, "benchmarks": {"bench.py": old}}
    errors = bench_tool.compare_baseline(current, baseline, 0.15)
    assert len(errors) == 1
    assert ("no comparable benchmark pairs" if bound else "workload") in errors[0]

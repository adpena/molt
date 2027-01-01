from __future__ import annotations


import importlib
import json
from pathlib import Path
import subprocess
from types import SimpleNamespace

import pytest

from molt import disk_capacity as DISK_CAPACITY
from molt.cli.diagnostic_text import cargo_failure_summary
from molt.cli.models import _RuntimeArtifactState
from molt.cargo_execution_policy import (
    CARGO_WRAPPER_ENV_NAMES,
    RUST_COMPILER_CACHE_ENV,
    normalize_cargo_environment,
)
from molt.disk_capacity import DiskCapacityError
from molt.storage_settings import HOST_STORAGE
from tests.runtime_build_identity_helper import RuntimeFixtureRoot, runtime_cargo_plan


CARGO = importlib.import_module("molt.cli.cargo_execution")
RUNTIME = importlib.import_module("molt.cli.runtime_native_build")
RUNTIME_WASM_SUPPORT = importlib.import_module("molt.cli.runtime_wasm_build_support")


pytestmark = pytest.mark.usefixtures("admitted_build_capacity")


@pytest.fixture(autouse=True)
def _isolated_compiler_cache(monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> None:
    from tests.kache_test_support import isolate_compiler_cache_environment

    isolate_compiler_cache_environment(monkeypatch, tmp_path)


def _cargo_env(target_root: Path, **values: str) -> dict[str, str]:
    return {"CARGO_TARGET_DIR": str(target_root), **values}


def _run_cargo(
    cmd: list[str],
    *,
    cwd: Path,
    env: dict[str, str],
    timeout: float | None,
    json_output: bool,
    label: str,
) -> CARGO.CargoExecutionResult:
    """One admitted Cargo attempt with its evidence, as the plan runner records it."""
    del json_output, label
    execution_env, _policies = normalize_cargo_environment(env, cwd=cwd)
    build = CARGO._run_cargo_attempt(
        cmd,
        cwd=cwd,
        env=execution_env,
        timeout=timeout,
        tempfile_runner=None,
        progress_label=None,
        resolved_environment=True,
    )
    attempt = CARGO._cargo_attempt(
        build, index=1, wrapper=None, duration_seconds=0.0, failure_kind=None
    )
    return CARGO.CargoExecutionResult(build, attempts=(attempt,), retry_reason=None)


def _completed(
    command: list[str],
    returncode: int,
    *,
    stdout: str | bytes = "",
    stderr: str | bytes = "",
    elapsed_s: float = 0.01,
    peak_process_kb: int = 32,
    peak_tree_kb: int = 64,
) -> subprocess.CompletedProcess[object]:
    result: subprocess.CompletedProcess[object] = subprocess.CompletedProcess(
        command, returncode, stdout, stderr
    )
    result.elapsed_s = elapsed_s  # type: ignore[attr-defined]
    result.peak = SimpleNamespace(rss_kb=peak_process_kb)  # type: ignore[attr-defined]
    result.peak_total = SimpleNamespace(rss_kb=peak_tree_kb)  # type: ignore[attr-defined]
    result.timed_out = False  # type: ignore[attr-defined]
    result.guard_signal = None  # type: ignore[attr-defined]
    return result


def _guard_infrastructure_error(
    command: list[str],
    *,
    child_returncode: int,
    stderr: str = "",
) -> Exception:
    """The typed error the guarded runner raises for a guard-owned failure."""
    from molt.process_guard import GuardInfrastructureError
    from tools.memory_guard_core.process_custody import GuardInfrastructureFailure

    result = _completed(
        list(command), 125 if child_returncode == 0 else child_returncode, stderr=stderr
    )
    result.child_returncode = child_returncode  # type: ignore[attr-defined]
    result.infrastructure_failure = GuardInfrastructureFailure(  # type: ignore[attr-defined]
        "temporary_artifact_custody", ("receipt unavailable",)
    )
    return GuardInfrastructureError(command, result)


@pytest.mark.parametrize("explicit", [None, "0", "1"])
def test_canonical_cargo_environment_defaults_incremental_on(
    monkeypatch: pytest.MonkeyPatch,
    explicit: str | None,
    developer_host_context: None,
) -> None:
    for name in CARGO_WRAPPER_ENV_NAMES:
        monkeypatch.delenv(name, raising=False)
    monkeypatch.setenv(RUST_COMPILER_CACHE_ENV, "off")
    if explicit is None:
        monkeypatch.delenv("CARGO_INCREMENTAL", raising=False)
    else:
        monkeypatch.setenv("CARGO_INCREMENTAL", explicit)

    env = CARGO._cargo_build_env()

    assert env["CARGO_INCREMENTAL"] == ("1" if explicit is None else explicit)


def test_empty_or_untyped_attempts_fall_back_to_one_typed_terminal_record() -> None:
    result = _completed(
        ["cargo", "check"],
        101,
        stderr="error: terminal cargo failure",
        elapsed_s=0.25,
        peak_process_kb=12,
        peak_tree_kb=24,
    )
    result.attempts = ()  # type: ignore[attr-defined]

    evidence = CARGO.cargo_execution_evidence(result)

    assert evidence["attempt_count"] == 1
    assert evidence["duration_seconds"] == pytest.approx(0.25)
    assert evidence["peak_process_rss_bytes"] == 12 * 1024
    assert evidence["peak_tree_rss_bytes"] == 24 * 1024
    attempts = evidence["attempts"]
    assert isinstance(attempts, list)
    assert attempts[0]["stderr"] == "error: terminal cargo failure"


def test_guard_timeout_is_preserved_in_execution_evidence(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    command = ["cargo", "build"]
    timed_out = _completed(command, 124, stderr="memory_guard: timeout")
    timed_out.timed_out = True  # type: ignore[attr-defined]
    monkeypatch.setattr(
        CARGO, "_run_completed_command", lambda *_args, **_kwargs: timed_out
    )

    result = _run_cargo(
        command,
        cwd=tmp_path,
        env=_cargo_env(tmp_path / "cargo-target"),
        timeout=1.0,
        json_output=True,
        label="Runtime build",
    )

    evidence = CARGO.cargo_execution_evidence(result)
    assert evidence["timed_out"] is True
    assert evidence["attempts"][0]["timed_out"] is True


@pytest.mark.parametrize("platform", ["darwin", "linux", "win32"])
def test_cargo_capacity_rejection_has_probe_evidence_and_never_spawns(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    platform: str,
) -> None:
    executed: list[list[str]] = []
    target = tmp_path / "cargo-target"
    monkeypatch.setattr(DISK_CAPACITY, "sys", SimpleNamespace(platform=platform))
    monkeypatch.setattr(
        DISK_CAPACITY,
        "_default_measure_free_bytes",
        lambda _path: HOST_STORAGE.build_floor.bytes - 1,
    )
    monkeypatch.setattr(
        DISK_CAPACITY,
        "_darwin_important_usage_bytes",
        lambda path: HOST_STORAGE.build_floor.bytes - 1,
    )
    monkeypatch.setattr(
        CARGO,
        "_run_completed_command",
        lambda command, **_kwargs: executed.append(command),
    )

    with pytest.raises(DiskCapacityError) as caught:
        _run_cargo(
            ["cargo", "build"],
            cwd=tmp_path,
            env=_cargo_env(target),
            timeout=1.0,
            json_output=True,
            label="Capacity rejection",
        )

    assert executed == []
    assert caught.value.diagnostic["status"] == "rejected"
    assert caught.value.diagnostic["probes"] == [
        {
            "requested_path": str(target.resolve()),
            "measured_path": str(tmp_path.resolve()),
            "free_bytes": HOST_STORAGE.build_floor.bytes - 1,
            "important_usage_bytes": (
                HOST_STORAGE.build_floor.bytes - 1 if platform == "darwin" else None
            ),
            "available_bytes": HOST_STORAGE.build_floor.bytes - 1,
            "measurement": (
                "darwin-important-usage" if platform == "darwin" else "filesystem"
            ),
            "required_bytes": HOST_STORAGE.build_floor.bytes,
            "error": None,
        }
    ]
    assert not target.exists()


def test_cargo_requires_explicit_target_declaration_before_spawn(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    executed: list[list[str]] = []
    monkeypatch.setattr(
        CARGO,
        "_run_completed_command",
        lambda command, **_kwargs: executed.append(command),
    )

    with pytest.raises(ValueError, match="explicit CARGO_TARGET_DIR"):
        _run_cargo(
            ["cargo", "build", "--target-dir", "command-only-target"],
            cwd=tmp_path,
            env={},
            timeout=1.0,
            json_output=True,
            label="Missing target declaration",
        )

    assert executed == []


def test_cargo_rejects_conflicting_command_target_before_spawn(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    executed: list[list[str]] = []
    monkeypatch.setattr(
        CARGO,
        "_run_completed_command",
        lambda command, **_kwargs: executed.append(command),
    )

    with pytest.raises(ValueError, match="--target-dir conflicts"):
        _run_cargo(
            ["cargo", "build", "--target-dir=other-target"],
            cwd=tmp_path,
            env=_cargo_env(tmp_path / "cargo-target"),
            timeout=1.0,
            json_output=True,
            label="Conflicting target declaration",
        )

    assert executed == []


def test_cargo_admits_explicit_build_dir_as_a_second_output_root(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    target = tmp_path / "a-target"
    build_dir = tmp_path / "z-build-dir"
    target.mkdir()
    build_dir.mkdir()
    free_by_path = {
        target.resolve(): HOST_STORAGE.build_floor.bytes + 1,
        build_dir.resolve(): HOST_STORAGE.build_floor.bytes - 1,
    }
    executed: list[list[str]] = []
    monkeypatch.setattr(
        DISK_CAPACITY,
        "_default_measure_free_bytes",
        lambda path: free_by_path[path],
    )
    monkeypatch.setattr(
        DISK_CAPACITY, "_darwin_important_usage_bytes", lambda path: free_by_path[path]
    )
    monkeypatch.setattr(
        CARGO,
        "_run_completed_command",
        lambda command, **_kwargs: executed.append(command),
    )

    with pytest.raises(DiskCapacityError) as caught:
        _run_cargo(
            ["cargo", "build"],
            cwd=tmp_path,
            env=_cargo_env(
                target,
                CARGO_BUILD_BUILD_DIR=str(build_dir),
            ),
            timeout=1.0,
            json_output=True,
            label="Build directory capacity rejection",
        )

    assert executed == []
    probes = caught.value.diagnostic["probes"]
    assert [probe["requested_path"] for probe in probes] == [
        str(target.resolve()),
        str(build_dir.resolve()),
    ]
    assert [probe["free_bytes"] for probe in probes] == [
        HOST_STORAGE.build_floor.bytes + 1,
        HOST_STORAGE.build_floor.bytes - 1,
    ]


def test_cargo_json_diagnostic_keeps_literal_unicode_line_separators() -> None:
    rendered = "error: source\u2028text\u2029context\n"
    stdout = (
        json.dumps(
            {
                "reason": "compiler-message",
                "message": {"level": "error", "message": "short", "rendered": rendered},
            },
            ensure_ascii=False,
        )
        + "\r\n"
    )
    assert (
        cargo_failure_summary(
            cargo_stdout=stdout,
            cargo_stderr="error: wrong later stderr diagnostic",
            fallback="wrong fallback",
        )
        == rendered.strip()
    )


def test_terminal_cargo_summary_preserves_signal_after_long_command() -> None:
    command = "/usr/bin/kache /usr/bin/rustc " + ("--extern dependency " * 500)
    summary = cargo_failure_summary(
        cargo_stdout="",
        cargo_stderr=(
            "error: could not compile `molt-runtime` (lib)\n"
            f"process didn't exit successfully: `{command}` (signal: 9, SIGKILL: kill)\n"
        ),
        fallback="Cargo exited with code 101",
    )

    assert "could not compile `molt-runtime`" in summary
    assert "signal: 9, SIGKILL" in summary
    assert "Cargo exited with code 101" in summary
    assert len(summary) <= 2_000


def test_failed_build_script_summary_names_its_own_error() -> None:
    cargo = "error: failed to run custom build command for `demo v0.1.0`\n\n"
    for own, expected in (
        ("  cargo:warning=/x/a.c:7:2: error: no signals\n", "/x/a.c:7:2: error: no"),
        ("  thread 'main' panicked at build.rs:3:5:\n  no SDK\n", "no SDK"),
    ):
        summary = cargo_failure_summary(
            cargo_stdout="", cargo_stderr=cargo + own, fallback="code 101"
        )
        assert expected in summary, summary


# The shape of the 2026-11-30 failures (HF-1027): Cargo's progress lines
# first, the error in the middle, a rustc command line of several thousand
# characters last.
_KACHE_FAILURE_STDERR = (
    "".join(f"   Compiling crate{i} v0.1.0\n" for i in range(400))
    + "error: daemon compilation did not complete; the compiler will not be run "
    "again locally: waiting for compiler completion: incomplete compiler "
    "execution response\n"
    + "error: could not compile `molt-runtime` (lib)\n\nCaused by:\n"
    + "  process didn't exit successfully: `/usr/bin/kache /usr/bin/rustc "
    + "--extern dependency " * 600
    + "` (exit status: 1)\n"
)


def test_backend_cargo_failure_names_its_error_not_the_command_tail() -> None:
    from molt.cli.backend_binary import _completed_process_failure_detail

    detail = _completed_process_failure_detail(
        "backend cargo build",
        subprocess.CompletedProcess(["cargo"], 101, "", _KACHE_FAILURE_STDERR),
    )
    assert detail.startswith("backend cargo build failed (exit 101):")
    assert "incomplete compiler execution response" in detail
    assert "exit status: 1" in detail
    assert "--extern dependency --extern" not in detail


def test_runtime_wasm_failure_summary_names_its_error_not_progress(
    tmp_path: Path,
) -> None:
    from molt.cli.runtime_wasm_failure import record_runtime_wasm_failure

    state = _RuntimeArtifactState()
    record_runtime_wasm_failure(
        state,
        project_root=tmp_path,
        stage="combined-cargo",
        summary="Runtime wasm combined build failed",
        stderr=_KACHE_FAILURE_STDERR,
        returncode=101,
    )
    failure = state.runtime_wasm_build_failure
    assert failure is not None
    assert "incomplete compiler execution response" in failure.summary
    assert "Compiling crate0" not in failure.summary


def test_native_failure_receipt_carries_attempts_signal_timing_and_rss(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    command = ["cargo", "rustc"]
    results = iter(
        (
            _completed(
                command,
                101,
                stderr=(
                    "error: could not compile `molt-runtime`\n"
                    "process didn't exit successfully (signal: 9, SIGKILL: kill)"
                ),
                elapsed_s=2.5,
                peak_process_kb=300,
                peak_tree_kb=400,
            ),
        )
    )
    monkeypatch.setattr(
        CARGO, "_run_completed_command", lambda *_args, **_kwargs: next(results)
    )
    cargo_result = _run_cargo(
        command,
        cwd=tmp_path,
        env=_cargo_env(
            tmp_path / "cargo-target",
        ),
        timeout=10.0,
        json_output=True,
        label="Runtime build",
    )
    monkeypatch.setattr(RUNTIME, "_build_state_root", lambda _root: tmp_path / "state")
    state = _RuntimeArtifactState()

    assert not RUNTIME._record_native_runtime_failure(
        state,
        project_root=tmp_path,
        stage="cargo",
        summary="release runtime compile failed",
        command=command,
        cargo_stdout=cargo_result.stdout,
        cargo_stderr=cargo_result.stderr,
        returncode=cargo_result.returncode,
        cargo_result=cargo_result,
    )
    failure = state.native_runtime_build_failure
    assert failure is not None and failure.evidence_path is not None
    payload = json.loads(failure.evidence_path.read_text(encoding="utf-8"))
    assert payload["schema"] == "molt.native-runtime-build-failure.v2"
    assert payload["schema_version"] == 2
    execution = payload["cargo_execution"]
    assert execution["schema"] == "molt.cargo-execution.v2"
    assert execution["attempt_count"] == 1
    assert execution["retry_reason"] is None
    assert payload["duration_seconds"] == pytest.approx(2.5)
    assert payload["peak_process_rss_bytes"] == 300 * 1024
    assert payload["peak_tree_rss_bytes"] == 400 * 1024
    assert payload["signal"]["name"] == "SIGKILL"
    assert execution["attempts"][0]["schema"] == "molt.cargo-attempt.v2"
    assert "could not compile" in execution["attempts"][0]["stderr"]
    assert failure.json_payload()["attempt_count"] == 1


def test_resolved_runtime_plan_never_changes_environment_or_retries(
    runtime_fixture_root: RuntimeFixtureRoot,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    plan = runtime_cargo_plan(
        tmp_path,
        fixture_root=runtime_fixture_root,
        env=_cargo_env(
            tmp_path / "cargo-target",
            CARGO_INCREMENTAL="0",
        ),
        cargo_command=("cargo", "rustc"),
    )
    calls: list[dict[str, object]] = []

    def run(command: list[str], **kwargs: object):
        calls.append(kwargs)
        assert command == list(plan.command)
        assert kwargs["env"] is plan.environment
        return _completed(command, 2, stderr="error: could not compile `molt-runtime`")

    monkeypatch.setattr(CARGO, "_run_completed_command", run)
    monkeypatch.setattr(
        CARGO,
        "normalize_cargo_environment",
        lambda _env: pytest.fail("captured plan must not be renormalized"),
    )
    result = CARGO._run_resolved_cargo_plan(
        plan, timeout=1.0, json_output=True, label="Exact runtime build"
    )
    assert len(calls) == 1
    assert result.returncode == 2
    assert result.retry_reason is None
    assert len(result.attempts) == 1
    assert result.attempts[0].failure_kind is None


def test_resolved_plan_drift_preserves_guarded_execution_evidence(
    runtime_fixture_root: RuntimeFixtureRoot,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    plan = runtime_cargo_plan(
        tmp_path,
        fixture_root=runtime_fixture_root,
        env=_cargo_env(tmp_path / "cargo-target"),
        cargo_command=("cargo", "rustc"),
    )

    def run(command: list[str], **_kwargs: object):
        config = tmp_path / ".cargo" / "config.toml"
        config.parent.mkdir()
        config.write_text("[build]\njobs = 1\n", encoding="utf-8")
        return _completed(
            command, 0, stdout="captured build diagnostics", peak_tree_kb=123
        )

    monkeypatch.setattr(CARGO, "_run_completed_command", run)
    with pytest.raises(
        CARGO.CargoPlanExecutionError, match="changed during execution"
    ) as caught:
        CARGO._run_resolved_cargo_plan(
            plan, timeout=1.0, json_output=True, label="Exact runtime build"
        )
    evidence = CARGO.cargo_execution_evidence(caught.value.cargo_result)
    assert evidence["attempt_count"] == 1
    assert evidence["peak_tree_rss_bytes"] == 123 * 1024
    assert evidence["attempts"][0]["stdout"] == "captured build diagnostics"


@pytest.mark.parametrize(
    ("arguments", "expected"),
    [
        (("cargo", "rustc"), "dev"),
        (("cargo", "rustc", "--release"), "release"),
        (("cargo", "rustc", "--profile", "dev-fast"), "dev-fast"),
        (("cargo", "rustc", "--profile=release-fast"), "release-fast"),
        (("cargo", "rustc", "--", "--profile", "unused"), "dev"),
    ],
)
def test_presented_profile_comes_only_from_cargo_arguments(
    runtime_fixture_root, tmp_path, arguments, expected
):
    plan = runtime_cargo_plan(
        tmp_path,
        fixture_root=runtime_fixture_root,
        env=_cargo_env(tmp_path / "cargo-target"),
        cargo_command=arguments,
    )
    assert plan.cargo_profile == expected


def test_source_compilation_presents_exact_plan_and_restores_status(
    runtime_fixture_root, tmp_path, monkeypatch
):
    import io
    from molt.cli import progress

    plan = runtime_cargo_plan(
        tmp_path,
        fixture_root=runtime_fixture_root,
        env=_cargo_env(tmp_path / "cargo-target"),
        cargo_command=("cargo", "rustc", "--profile", "dev-fast"),
    )
    stream = io.StringIO()

    def run(command, **kwargs):
        assert command == list(plan.command)
        assert kwargs["env"] is plan.environment
        assert kwargs["progress_label"] is None
        assert stream.getvalue().splitlines()[-1] == (
            f"molt: Runtime build (dev-fast, {plan.target})"
        )
        return _completed(command, 7, stdout="diagnostic", stderr="build failed")

    monkeypatch.setattr(CARGO, "_run_completed_command", run)
    with progress.BuildProgress(stream=stream):
        progress.phase("backend_pipeline")
        result = CARGO._run_resolved_cargo_plan(
            plan, timeout=1.0, json_output=False, label="Runtime build"
        )
    assert stream.getvalue().splitlines()[-1] == "molt: Generating and linking output"
    assert (result.returncode, result.stdout, result.stderr) == (
        7,
        "diagnostic",
        "build failed",
    )

from __future__ import annotations

import os
import subprocess
import sys
from dataclasses import replace
from pathlib import Path

from molt import python_interpreter
from molt.cli.output import build_output_path, json_command_failure, read_json_payload
from molt.python_environment_identity import PythonIdentityVerifier
from tools.compat.backends import BackendResult
from tools.compat.comparison import Outputs

REPO_ROOT = Path(__file__).resolve().parents[1]


def _harness_memory_guard():
    from tools import harness_memory_guard

    return harness_memory_guard


# ---------------------------------------------------------------------------
# Compilation and execution
# ---------------------------------------------------------------------------


def _repo_root() -> Path:
    return REPO_ROOT


def fuzz_build_env() -> dict[str, str]:
    env = os.environ.copy()
    env.setdefault("PYTHONPATH", "src")
    env["PYTHONHASHSEED"] = "0"
    env["MOLT_DETERMINISTIC"] = "1"
    return env


def resolve_fuzz_oracle() -> tuple[str, ...]:
    """Bind the pinned target once for generation and all reduction probes."""
    with PythonIdentityVerifier() as verifier:
        return python_interpreter.resolve_target_python_command(
            python_interpreter.parse_target_python_version(None),
            verifier=verifier,
            override=os.environ.get("MOLT_DIFF_PYTHON", "").strip() or None,
            cwd=_repo_root(),
        )


def run_guest(
    command: list[str], timeout: float, env: dict[str, str]
) -> tuple[str, str, int | None]:
    guard = _harness_memory_guard()
    limits = guard.limits_from_env("MOLT_TEST_SUITE", env)
    try:
        process = guard.guarded_completed_process(
            command,
            prefix="MOLT_TEST_SUITE",
            capture_output=True,
            text=False,
            timeout=timeout,
            env=env,
            limits=limits,
        )
    except subprocess.TimeoutExpired:
        return "", "", None
    result = BackendResult.from_process(process)
    if result.timed_out:
        return "", result.stderr, None
    if (
        process.cancelled
        or not process.descendants_closed
        or result.infrastructure_failure is not None
        or result.rss_limit_exceeded
        or result.guard_signal is not None
        or result.stdout is None
    ):
        raise RuntimeError(f"Fuzz guest did not complete: {command!r} {result.stderr}")
    return result.stdout, result.child_stderr or "", result.returncode


def run_fuzz_targets(
    source_path: str,
    oracle: tuple[str, ...],
    profile: str,
    timeout: float,
    targets: tuple[str, ...],
    reference: tuple[Path, Outputs] | None = None,
) -> dict[str, BackendResult]:
    """Use the corpus adapters, compiler selection and per-target deadlines."""
    from tests import molt_diff
    from tools.compat.backends import BackendAvailability, ItemBudget, TimeoutPolicy

    if not targets:
        raise ValueError("no comparison targets")
    policy = TimeoutPolicy(timeout, tuple((name, timeout, timeout) for name in targets))
    budget = ItemBudget.start(policy, targets, cpython=False)
    context = molt_diff._backend_execution_context(
        source_path, oracle, profile, None, budget=budget
    )
    if reference is not None:
        context = replace(context, reference=reference)
    results: dict[str, BackendResult] = {}
    for name in targets:
        result = molt_diff._run_backend_for_diff(
            backend=name, file_path=source_path, context=context
        )
        if isinstance(result, BackendAvailability):
            raise RuntimeError(f"{name} unavailable: {result.reason}")
        if (
            result.infrastructure_failure
            or result.resource_failure
            or result.guard_signal
        ):
            raise RuntimeError(f"{name} did not complete: {result.stderr}")
        results[name] = result
    return results


def compile_molt(
    source_path: str,
    profile: str,
    timeout: float,
    env: dict[str, str],
) -> tuple[str | None, str]:
    cmd = [
        sys.executable,
        "-m",
        "molt.cli",
        "build",
        "--profile",
        profile,
        "--deterministic",
        "--json",
        source_path,
    ]
    guard = _harness_memory_guard()
    limits = guard.limits_from_env("MOLT_TEST_SUITE", env)
    try:
        result = guard.guarded_completed_process(
            cmd,
            prefix="MOLT_TEST_SUITE",
            capture_output=True,
            text=True,
            timeout=timeout,
            env=env,
            cwd=str(_repo_root()),
            limits=limits,
        )
    except subprocess.TimeoutExpired:
        return None, "Molt build timed out"

    if result.returncode != 0:
        return (
            None,
            f"Molt build failed (rc={result.returncode}): "
            f"{json_command_failure(result.stdout, result.stderr)}",
        )
    try:
        binary = build_output_path(read_json_payload(result.stdout))
    except ValueError as exc:
        return None, f"Molt build output: {exc}"

    if not Path(binary).exists():
        return None, f"Binary not found at {binary}"

    return binary, ""

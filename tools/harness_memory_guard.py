#!/usr/bin/env python3
from __future__ import annotations

import contextlib
from dataclasses import dataclass, field, replace
import json
import math
import os
import uuid
from pathlib import Path
import shutil
import subprocess
import sys
import threading
import time
from collections.abc import Callable, Collection, Iterator, Mapping, Sequence
from types import ModuleType
from typing import Any

from tools import git_transfer, memory_guard, process_sentinel

from tools.memory_guard_core import harness_outcomes as _harness_outcomes
from tools.memory_guard_core import reporting as _reporting
from tools.memory_guard_core.memory_limits import ResolvedMemoryLimits
from tools.memory_guard_core.repro_context import (
    REPRO_ERROR_SCHEMA,
    repro_context_text,
)
from tools.memory_guard_core.worker_peaks import WorkerPeakSummary


DEFAULT_POLL_INTERVAL_SEC = 0.10
TRUE_VALUES = {"1", "true", "yes", "on"}
FALSE_VALUES = {"0", "false", "no", "off"}
DEFAULT_COMMAND_PROFILE_MAX_MB = 16.0
TERMINATED_PGID_TTL_SEC = 60.0
HARD_RSS_LIMIT_GB = memory_guard.DEFAULT_HARD_MAX_RSS_GB - 0.001
HARD_GLOBAL_RSS_LIMIT_GB = memory_guard.DEFAULT_HARD_MAX_GLOBAL_RSS_GB - 0.001
HARD_CHILD_RLIMIT_GB = memory_guard.DEFAULT_HARD_MAX_CHILD_RLIMIT_GB - 0.001
CODEX_INTERACTIVE_MAX_PROCESS_RSS_GB = 18.0
CODEX_INTERACTIVE_MAX_TOTAL_RSS_GB = 24.0
CODEX_INTERACTIVE_MAX_GLOBAL_RSS_GB = 36.0
_REPO_ROOT = Path(__file__).resolve().parents[1]


from molt.dx import (  # noqa: E402
    CANONICAL_ROOT_ENV_KEYS as _CANONICAL_ROOT_ENV_KEYS,
    CANONICAL_RUN_ENV_KEYS as _CANONICAL_RUN_ENV_KEYS,
    RunContext,
    prefers_external_artifacts,
)
from molt.cargo_execution_policy import cargo_subprocess_environment  # noqa: E402
from molt.guard_scope import require_guard_stem  # noqa: E402
from molt.lease_cgroup import GateCgroup, held_grant, own_cgroup  # noqa: E402
from molt.memory_guard_paths import harness_guard_artifact_dir  # noqa: E402
from molt.llvm_linker_roles import lexical_executable_path  # noqa: E402
from molt import process_model as _process_model  # noqa: E402
from molt.process_spawn import ProcessGroupKwargs, detached_process_group_kwargs  # noqa: E402
from molt.process_environment import NameRule as NameRule  # noqa: E402
from molt.process_environment import (  # noqa: E402
    ProcessEnvironment,
    ProcessEnvironmentBuilder,
)
from tools.compat import diff_output_layout  # noqa: E402

CANONICAL_ROOT_ENV_KEYS = _CANONICAL_ROOT_ENV_KEYS
CANONICAL_RUN_ENV_KEYS = _CANONICAL_RUN_ENV_KEYS

_TERMINATED_PGIDS: dict[int, float] = {}
_TERMINATED_PGIDS_LOCK = threading.Lock()
_AUTO_SENTINEL_SUPPRESSORS = 0
_AUTO_SENTINEL_SUPPRESSORS_LOCK = threading.Lock()


def canonical_interpreter(executable: str) -> str:
    """Resolve an interpreter command to an absolute, existing path.

    `sys.executable` under `uv run` is an absolute `.venv/bin/python3` symlink
    chain; a relative form (e.g. resolved against a relative repo root by a
    caller) breaks under the memory guard's `cwd`-relative spawn. Resolve to an
    absolute path so the guarded subprocess can exec it regardless of cwd,
    preserving the selected symlink entrypoint and its virtual environment.
    Fail closed with a clear error rather than emit a relative path the guard
    will mis-resolve.

    This is the construction-time complement to
    ``memory_guard._resolve_relative_executable`` (the spawn-time bug-class fix):
    callers canonicalize the interpreter they intend to hand the guard so a
    relative form never reaches the spawn boundary in the first place.
    """
    path = Path(executable)
    if not path.is_absolute():
        resolved = shutil.which(executable)
        if resolved is None:
            raise FileNotFoundError(
                f"CPython baseline interpreter not found on PATH: {executable!r}"
            )
        path = Path(resolved)
    abs_path = lexical_executable_path(path)
    if not abs_path.exists():
        raise FileNotFoundError(f"CPython baseline interpreter missing: {abs_path}")
    return str(abs_path)


def _launched_argv(
    command: Sequence[str], child: memory_guard.GuardedChildProcess | None
) -> list[str]:
    """Return the argv the guard launched, as ``CompletedProcess.args`` reports it.

    It can differ from the request: a timed Python child runs under
    ``-X faulthandler`` (HF-779). Without a launched child it is the request.
    """
    return list(command if child is None else child.command)


class GuardedCompletedProcess[Output: str | bytes](subprocess.CompletedProcess[Output]):
    def __init__(
        self,
        args: Sequence[str],
        returncode: int,
        stdout: Output | None,
        stderr: Output | None,
        *,
        elapsed_s: float | None,
        launched_argv: Sequence[str] | None = None,
        child_elapsed_s: float | None = None,
        cleanup_elapsed_s: float | None = None,
        violation: memory_guard.RssViolation | None = None,
        peak: memory_guard.RssViolation | None = None,
        peak_total: memory_guard.RssViolation | None = None,
        timed_out: bool = False,
        limit_at_violation: ResolvedMemoryLimits | None = None,
        violation_trees: Sequence[memory_guard.RssViolation] = (),
        peak_trees: Sequence[memory_guard.RssViolation] = (),
        orphaned_process_groups: Sequence[int] = (),
        cargo_incremental_quarantine: (
            memory_guard.CargoIncrementalQuarantine | None
        ) = None,
        child_process: memory_guard.GuardedChildProcess | None = None,
        owned_process_identities: Sequence[
            tuple[int, memory_guard.ProcessIdentity]
        ] = (),
        termination_reports: Sequence[memory_guard.GuardTerminationReport] = (),
        guard_signal: int | None = None,
        peak_job_commit_bytes: int | None = None,
        windows_job_cleanup: memory_guard.WindowsJobCleanup | None = None,
        temporary_artifacts: Mapping[str, object] | None = None,
        child_returncode: int | None = None,
        infrastructure_failure: memory_guard.GuardInfrastructureFailure | None = None,
        child_stderr: Output | None,
        sampling_telemetry: memory_guard.GuardSamplingTelemetry | None = None,
        sampling_interval_s: float | None = None,
        cancelled: bool = False,
        descendants_closed: bool = False,
        worker_peaks: WorkerPeakSummary | None = None,
        output_stall_s: float | None = None,
        child_cpu_seconds: float | None = None,
        dropped_output_bytes: tuple[int, int] | None = None,
    ) -> None:
        self.requested_argv = tuple(args)
        super().__init__(
            args=list(self.requested_argv if launched_argv is None else launched_argv),
            returncode=returncode,
            stdout=stdout,
            stderr=stderr,
        )
        self.dropped_output_bytes = dropped_output_bytes
        self.elapsed_s = elapsed_s
        self.child_elapsed_s = child_elapsed_s
        self.cleanup_elapsed_s = cleanup_elapsed_s
        self.violation = violation
        self.peak = peak
        self.peak_total = peak_total
        self.worker_peaks = worker_peaks
        self.timed_out = timed_out
        self.cancelled = cancelled
        self.descendants_closed = descendants_closed
        self.limit_at_violation = limit_at_violation
        self.violation_trees = tuple(violation_trees)
        self.peak_trees = tuple(peak_trees)
        self.orphaned_process_groups = tuple(orphaned_process_groups)
        self.cargo_incremental_quarantine = cargo_incremental_quarantine
        self.child_process = child_process
        self.owned_process_identities = tuple(owned_process_identities)
        self.termination_reports = tuple(termination_reports)
        self.guard_signal = guard_signal
        self.peak_job_commit_bytes = peak_job_commit_bytes
        self.windows_job_cleanup = windows_job_cleanup
        self.temporary_artifacts = temporary_artifacts
        self.child_returncode = child_returncode
        self.infrastructure_failure = infrastructure_failure
        # Child diagnostics and guard/reproduction context have different authority.
        self.child_stderr = child_stderr
        self.sampling_telemetry = sampling_telemetry
        self.sampling_interval_s = sampling_interval_s
        # The output bound that ended the command, when silence ended it.
        self.output_stall_s = output_stall_s
        self.child_cpu_seconds = child_cpu_seconds


def _claim_terminated_pgid(pgid: int) -> bool:
    now = time.monotonic()
    with _TERMINATED_PGIDS_LOCK:
        stale = [
            known_pgid
            for known_pgid, ts in _TERMINATED_PGIDS.items()
            if now - ts > TERMINATED_PGID_TTL_SEC
        ]
        for known_pgid in stale:
            _TERMINATED_PGIDS.pop(known_pgid, None)
        if pgid in _TERMINATED_PGIDS:
            return False
        _TERMINATED_PGIDS[pgid] = now
        return True


def _note_auto_sentinel_suppressor_entered() -> None:
    global _AUTO_SENTINEL_SUPPRESSORS
    with _AUTO_SENTINEL_SUPPRESSORS_LOCK:
        _AUTO_SENTINEL_SUPPRESSORS += 1


def _note_auto_sentinel_suppressor_exited() -> None:
    global _AUTO_SENTINEL_SUPPRESSORS
    with _AUTO_SENTINEL_SUPPRESSORS_LOCK:
        _AUTO_SENTINEL_SUPPRESSORS = max(0, _AUTO_SENTINEL_SUPPRESSORS - 1)


def _sentinel_active() -> bool:
    with _AUTO_SENTINEL_SUPPRESSORS_LOCK:
        return _AUTO_SENTINEL_SUPPRESSORS > 0


def repo_sentinel_active_env_key(prefix: str) -> str:
    normalized = require_guard_stem(prefix) or "MOLT"
    return f"{normalized}_REPO_SENTINEL_ACTIVE"


def _external_repo_sentinel_active(
    prefix: str,
    env: Mapping[str, str] | None,
) -> bool:
    source = _effective_env(env)
    # repo_sentinel_active_env_key validates the stem once; the root scope's
    # "MOLT" spelling is its output, never a registered stem to validate again.
    return _env_bool(
        source,
        [repo_sentinel_active_env_key(prefix), "MOLT_REPO_SENTINEL_ACTIVE"],
        default=False,
    )


@dataclass(frozen=True, slots=True)
class HarnessMemoryLimits:
    enabled: bool
    max_process_rss_gb: float
    max_total_rss_gb: float
    max_global_rss_gb: float
    poll_interval: float
    child_rlimit_gb: float | None = None
    adaptive_prefix: str = "MOLT"
    dynamic_process_rss: bool = False
    dynamic_total_rss: bool = False
    dynamic_global_rss: bool = False
    dynamic_child_rlimit: bool = False
    interactive_budget: bool = False
    max_process_rss_kb: int = field(init=False, repr=False)
    max_total_rss_kb: int = field(init=False, repr=False)
    max_global_rss_kb: int = field(init=False, repr=False)
    child_rlimit_kb: int | None = field(init=False, repr=False)

    def __post_init__(self) -> None:
        object.__setattr__(self, "enabled", True)
        object.__setattr__(
            self,
            "max_process_rss_kb",
            memory_guard.max_rss_kb_from_gb(self.max_process_rss_gb),
        )
        object.__setattr__(
            self,
            "max_total_rss_kb",
            memory_guard.max_rss_kb_from_gb(self.max_total_rss_gb),
        )
        object.__setattr__(
            self,
            "max_global_rss_kb",
            memory_guard.max_global_rss_kb_from_gb(self.max_global_rss_gb),
        )
        child_rlimit_gb = self.child_rlimit_gb
        if child_rlimit_gb is None:
            child_rlimit_gb = memory_guard.default_child_rlimit_gb(
                max_process_rss_gb=self.max_process_rss_gb,
                max_total_rss_gb=self.max_total_rss_gb,
                max_global_rss_gb=self.max_global_rss_gb,
            )
            object.__setattr__(self, "child_rlimit_gb", child_rlimit_gb)
        object.__setattr__(
            self,
            "child_rlimit_kb",
            None
            if child_rlimit_gb <= 0
            else memory_guard.child_rlimit_kb_from_gb(child_rlimit_gb),
        )

    def current_memory_limits(
        self,
        env: Mapping[str, str] | None = None,
        *,
        accounted_rss_kb: int = 0,
    ) -> ResolvedMemoryLimits:
        source = _effective_env(env)
        grant = held_grant(own_cgroup())

        def provider(accounted: int) -> memory_guard.AdaptiveMemoryBudget:
            return memory_guard.adaptive_memory_budget(
                self.adaptive_prefix,
                source,
                accounted_rss_kb=accounted,
            )

        return memory_guard.resolve_memory_limits(
            max_process_rss_kb=self.max_process_rss_kb,
            max_total_rss_kb=self.max_total_rss_kb,
            max_global_rss_kb=self.max_global_rss_kb,
            adaptive_budget_provider=provider,
            dynamic_process_rss=self.dynamic_process_rss,
            dynamic_total_rss=self.dynamic_total_rss,
            dynamic_global_rss=self.dynamic_global_rss,
            accounted_rss_kb=accounted_rss_kb,
            kernel_grant_kb=None if grant is None else grant // 1024,
        )

    def current_child_rlimit_kb(
        self,
        env: Mapping[str, str] | None = None,
        *,
        accounted_rss_kb: int = 0,
    ) -> int | None:
        if self.child_rlimit_gb is not None and self.child_rlimit_gb <= 0:
            return None
        if not self.dynamic_child_rlimit:
            return self.child_rlimit_kb
        current = self.current_memory_limits(
            env,
            accounted_rss_kb=accounted_rss_kb,
        )
        current_total_gb = current.max_total_rss_gb
        if current_total_gb is None:
            current_total_gb = current.max_process_rss_gb
        child_rlimit_gb = memory_guard.default_child_rlimit_gb(
            max_process_rss_gb=current.max_process_rss_gb,
            max_total_rss_gb=current_total_gb,
            max_global_rss_gb=current.max_global_rss_gb,
        )
        return memory_guard.child_rlimit_kb_from_gb(child_rlimit_gb)


@dataclass(frozen=True, slots=True)
class HarnessMemoryLimitDefaults:
    """Caller-specific fallbacks interpreted by the canonical env resolver."""

    max_process_rss_gb: float | None = None
    max_total_rss_gb: float | None = None
    max_global_rss_gb: float | None = None
    poll_interval: float = DEFAULT_POLL_INTERVAL_SEC
    child_rlimit_gb: float | None = None


def _label_from_prefix(prefix: str) -> str:
    normalized = require_guard_stem(prefix).lower() or "molt"
    return "".join(ch if ch.isalnum() else "_" for ch in normalized)


def _effective_env(env: Mapping[str, str] | None) -> Mapping[str, str]:
    if env is None:
        return ProcessEnvironment(os.environ)
    supplied = ProcessEnvironment(env)
    merged = ProcessEnvironmentBuilder(os.environ, rule=supplied.rule)
    merged.update(env)
    return ProcessEnvironment(merged)


def canonical_harness_env(
    env: Mapping[str, str] | None = None,
    *,
    repo_root: Path | None = None,
    force_default_keys: Collection[str] = (),
) -> ProcessEnvironment:
    """Return a subprocess env with DX-governed artifact/cache defaults installed."""

    root = (repo_root or _REPO_ROOT).resolve()
    merged = ProcessEnvironment(os.environ if env is None else env)
    resolved = ProcessEnvironmentBuilder(
        RunContext(
            root,
            session_prefix="guard",
            prefer_external_artifacts=prefers_external_artifacts(root, merged),
        ).canonical_env(
            merged,
            create_dirs=False,
            force_default_keys=force_default_keys,
            admit_toolchain_root=False,
        )
    )
    # Admit before defaults cross a process boundary and become indistinguishable
    # from explicit caller selections in the differential child.
    diff_output_layout.admit(
        resolved,
        repo_root=root,
        custody_root=Path(resolved["MOLT_DIFF_ROOT"]),
        explicit_outputs={
            key: merged[key]
            for key in diff_output_layout.OUTPUT_KEYS
            if merged.get(key)
        },
    )
    return ProcessEnvironment(resolved)


def _artifact_root_from_env(env: Mapping[str, str] | None) -> Path:
    return harness_guard_artifact_dir(_REPO_ROOT, env)


def _env_bool(
    env: Mapping[str, str],
    names: Sequence[str],
    *,
    default: bool,
) -> bool:
    for name in names:
        raw = env.get(name)
        if raw is None:
            continue
        lowered = raw.strip().lower()
        if lowered in TRUE_VALUES:
            return True
        if lowered in FALSE_VALUES:
            return False
    return default


def _env_float(
    env: Mapping[str, str],
    names: Sequence[str],
    *,
    default: float,
    strict: bool = False,
    positive: bool = False,
) -> float:
    value = _env_float_optional(
        env,
        names,
        strict=strict,
        positive=positive,
    )
    return default if value is None else value


def _env_float_optional(
    env: Mapping[str, str],
    names: Sequence[str],
    *,
    strict: bool = False,
    positive: bool = False,
) -> float | None:
    for name in names:
        raw = env.get(name)
        if raw is None or not raw.strip():
            continue
        try:
            value = float(raw)
        except ValueError as exc:
            if strict:
                raise ValueError(f"{name} must be a finite number") from exc
            continue
        if strict and not math.isfinite(value):
            raise ValueError(f"{name} must be a finite number")
        if strict and positive and value <= 0:
            raise ValueError(f"{name} must be greater than zero")
        return value
    return None


def _clamp_hard_limit(value: float, hard_limit_gb: float) -> float:
    return min(value, hard_limit_gb)


def _codex_interactive_shell(source: Mapping[str, str]) -> bool:
    if source.get("CODEX_SHELL", "").strip() == "1":
        return True
    origin = source.get("CODEX_INTERNAL_ORIGINATOR_OVERRIDE", "")
    if "Codex" in origin:
        return True
    return False


def _cap_dynamic_interactive_budget(
    *,
    source: Mapping[str, str],
    process_override: float | None,
    total_override: float | None,
    global_override: float | None,
    process_gb: float,
    total_gb: float,
    global_gb: float,
) -> tuple[float, float, float, bool]:
    if not _codex_interactive_shell(source):
        return process_gb, total_gb, global_gb, False
    capped = False
    if process_override is None:
        process_gb = min(process_gb, CODEX_INTERACTIVE_MAX_PROCESS_RSS_GB)
        capped = True
    if total_override is None:
        total_gb = min(total_gb, CODEX_INTERACTIVE_MAX_TOTAL_RSS_GB)
        capped = True
    if global_override is None:
        global_gb = min(global_gb, CODEX_INTERACTIVE_MAX_GLOBAL_RSS_GB)
        capped = True
    return process_gb, total_gb, global_gb, capped


def enabled_from_env(
    prefix: str,
    env: Mapping[str, str] | None = None,
) -> bool:
    del prefix, env
    return True


def limits_from_env(
    prefix: str,
    env: Mapping[str, str] | None = None,
    *,
    defaults: HarnessMemoryLimitDefaults | None = None,
    strict: bool = False,
) -> HarnessMemoryLimits:
    source = _effective_env(env)
    normalized = require_guard_stem(prefix)
    resolved_defaults = defaults or HarnessMemoryLimitDefaults()
    adaptive_budget = memory_guard.adaptive_memory_budget(normalized, source)
    process_override = _env_float_optional(
        source,
        [f"{normalized}_MAX_PROCESS_RSS_GB", "MOLT_MAX_PROCESS_RSS_GB"],
        strict=strict,
        positive=strict,
    )
    process_gb = (
        process_override
        if process_override is not None
        else (
            adaptive_budget.max_process_rss_gb
            if resolved_defaults.max_process_rss_gb is None
            else resolved_defaults.max_process_rss_gb
        )
    )
    total_override = _env_float_optional(
        source,
        [f"{normalized}_MAX_TOTAL_RSS_GB", "MOLT_MAX_TOTAL_RSS_GB"],
        strict=strict,
        positive=strict,
    )
    total_gb = (
        total_override
        if total_override is not None
        else (
            adaptive_budget.max_total_rss_gb
            if resolved_defaults.max_total_rss_gb is None
            else resolved_defaults.max_total_rss_gb
        )
    )
    global_override = _env_float_optional(
        source,
        [f"{normalized}_MAX_GLOBAL_RSS_GB", "MOLT_MAX_GLOBAL_RSS_GB"],
        strict=strict,
        positive=strict,
    )
    global_gb = (
        global_override
        if global_override is not None
        else (
            adaptive_budget.max_global_rss_gb
            if resolved_defaults.max_global_rss_gb is None
            else resolved_defaults.max_global_rss_gb
        )
    )
    effective_process_override = (
        process_override
        if process_override is not None
        else resolved_defaults.max_process_rss_gb
    )
    effective_total_override = (
        total_override
        if total_override is not None
        else resolved_defaults.max_total_rss_gb
    )
    effective_global_override = (
        global_override
        if global_override is not None
        else resolved_defaults.max_global_rss_gb
    )
    process_gb, total_gb, global_gb, interactive_budget = (
        _cap_dynamic_interactive_budget(
            source=source,
            process_override=effective_process_override,
            total_override=effective_total_override,
            global_override=effective_global_override,
            process_gb=process_gb,
            total_gb=total_gb,
            global_gb=global_gb,
        )
    )
    global_gb = _clamp_hard_limit(
        global_gb,
        min(HARD_GLOBAL_RSS_LIMIT_GB, adaptive_budget.max_global_rss_gb),
    )
    total_gb = _clamp_hard_limit(total_gb, min(HARD_RSS_LIMIT_GB, global_gb))
    process_gb = _clamp_hard_limit(process_gb, min(HARD_RSS_LIMIT_GB, total_gb))
    poll_interval = _env_float(
        source,
        [f"{normalized}_MEMORY_GUARD_POLL_SEC", "MOLT_MEMORY_GUARD_POLL_SEC"],
        default=resolved_defaults.poll_interval,
        strict=strict,
        positive=strict,
    )
    if poll_interval <= 0:
        poll_interval = DEFAULT_POLL_INTERVAL_SEC
    child_rlimit_override = _env_float_optional(
        source,
        [f"{normalized}_CHILD_RLIMIT_GB", "MOLT_CHILD_RLIMIT_GB"],
        strict=strict,
    )
    child_rlimit_gb = (
        child_rlimit_override
        if child_rlimit_override is not None
        else (
            memory_guard.default_child_rlimit_gb(
                max_process_rss_gb=process_gb,
                max_total_rss_gb=total_gb,
                max_global_rss_gb=global_gb,
            )
            if resolved_defaults.child_rlimit_gb is None
            else resolved_defaults.child_rlimit_gb
        )
    )
    if child_rlimit_gb > 0:
        child_rlimit_cap_gb = (
            memory_guard.default_child_rlimit_gb(
                max_process_rss_gb=process_gb,
                max_total_rss_gb=total_gb,
                max_global_rss_gb=global_gb,
            )
            if (
                child_rlimit_override is None
                and resolved_defaults.child_rlimit_gb is None
            )
            else HARD_CHILD_RLIMIT_GB
        )
        child_rlimit_gb = _clamp_hard_limit(child_rlimit_gb, child_rlimit_cap_gb)
    return HarnessMemoryLimits(
        enabled=True,
        max_process_rss_gb=process_gb,
        max_total_rss_gb=total_gb,
        max_global_rss_gb=global_gb,
        poll_interval=poll_interval,
        child_rlimit_gb=child_rlimit_gb,
        adaptive_prefix=normalized,
        dynamic_process_rss=effective_process_override is None,
        dynamic_total_rss=effective_total_override is None,
        dynamic_global_rss=effective_global_override is None,
        dynamic_child_rlimit=(
            child_rlimit_override is None and resolved_defaults.child_rlimit_gb is None
        ),
        interactive_budget=interactive_budget,
    )


def limits_summary(limits: HarnessMemoryLimits) -> dict[str, object]:
    return {
        "enabled": limits.enabled,
        "max_process_rss_gb": limits.max_process_rss_gb,
        "max_total_rss_gb": limits.max_total_rss_gb,
        "max_global_rss_gb": limits.max_global_rss_gb,
        "child_rlimit_gb": limits.child_rlimit_gb,
        "poll_interval": limits.poll_interval,
        "dynamic_process_rss": limits.dynamic_process_rss,
        "dynamic_total_rss": limits.dynamic_total_rss,
        "dynamic_global_rss": limits.dynamic_global_rss,
        "dynamic_child_rlimit": limits.dynamic_child_rlimit,
        "interactive_budget": limits.interactive_budget,
    }


def limits_status_line(limits: HarnessMemoryLimits) -> str:
    return (
        "Memory guard: "
        f"enabled={limits.enabled} "
        f"process={limits.max_process_rss_gb:.2f}GB "
        f"tree={limits.max_total_rss_gb:.2f}GB "
        f"global={limits.max_global_rss_gb:.2f}GB "
        f"interactive={limits.interactive_budget} "
        f"dynamic={limits.dynamic_global_rss}"
    )


def timeout_from_env(
    prefix: str,
    env: Mapping[str, str] | None = None,
    *,
    explicit: float | None = None,
    default: float | None = None,
) -> float | None:
    if explicit is not None:
        return explicit
    source = _effective_env(env)
    normalized = require_guard_stem(prefix)
    for name in (f"{normalized}_TIMEOUT_SEC", "MOLT_TEST_PROCESS_TIMEOUT_SEC"):
        raw = source.get(name)
        if raw is None or not raw.strip():
            continue
        lowered = raw.strip().lower()
        if lowered in FALSE_VALUES:
            return None
        try:
            parsed = float(raw)
        except ValueError:
            continue
        return parsed if parsed > 0 else None
    return default


def command_profile_log_path(
    env: Mapping[str, str] | None = None,
    *,
    repo_root: Path | None = None,
) -> Path:
    """Return the default structured command-profile log path."""

    source = os.environ if env is None else env
    root = (repo_root or _REPO_ROOT).resolve()
    raw_path = source.get("MOLT_GUARD_PROFILE_LOG", "").strip()
    if raw_path:
        path = Path(raw_path).expanduser()
        return path if path.is_absolute() else root / path
    return harness_guard_artifact_dir(root, source) / "commands.jsonl"


def command_profile_incident_dir(profile_log: Path) -> Path:
    """The retained incident directory beside the selected command profile."""
    return profile_log.parent / "incidents"


def _max_bytes_from_mb(value: float | None) -> int | None:
    if value is None:
        return None
    if value <= 0:
        return None
    return max(1024, int(value * 1024 * 1024))


def _rotate_jsonl_if_needed(
    path: Path,
    *,
    incoming_bytes: int,
    max_bytes: int | None,
) -> None:
    if max_bytes is None:
        return
    try:
        current_size = path.stat().st_size
    except (FileNotFoundError, OSError):
        return
    if current_size + incoming_bytes <= max_bytes:
        return
    rotated = path.with_name(f"{path.name}.1")
    with contextlib.suppress(OSError):
        rotated.unlink()
    with contextlib.suppress(OSError):
        path.replace(rotated)


def _append_jsonl(
    path: Path,
    payload: dict[str, object],
    *,
    max_bytes: int | None = None,
) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    line = json.dumps(payload, sort_keys=True) + "\n"
    _rotate_jsonl_if_needed(
        path,
        incoming_bytes=len(line.encode("utf-8")),
        max_bytes=max_bytes,
    )
    with path.open("a", encoding="utf-8") as handle:
        handle.write(line)


def _write_incident_record(directory: Path, payload: dict[str, object]) -> Path:
    """Write one incident's profile event to its own file and return it.

    The profile log rotates; an incident record must outlive that, so each
    gets a unique, atomically written file beside the log.
    """
    directory.mkdir(parents=True, exist_ok=True)
    stamp = "".join(ch for ch in str(payload["recorded_at"]) if ch.isalnum())
    path = directory / f"{stamp}-{os.getpid()}-{uuid.uuid4().hex[:12]}.json"
    scratch = path.with_suffix(".json.tmp")
    scratch.write_text(json.dumps(payload, sort_keys=True) + "\n", encoding="utf-8")
    scratch.replace(path)
    return path


_utc_timestamp = _harness_outcomes.utc_timestamp
_elapsed_text = _harness_outcomes.elapsed_text
_limit_text = _harness_outcomes.limit_text
_rss_limit_hint = _harness_outcomes.rss_limit_hint
_timeout_hint = _harness_outcomes.timeout_hint
_guard_stderr_message = _harness_outcomes.guard_stderr_message
_guard_timeout_message = _harness_outcomes.guard_timeout_message
_guard_exit_signal_message = _harness_outcomes.guard_exit_signal_message
_guard_parent_signal_message = _harness_outcomes.guard_parent_signal_message
_guard_orphan_cleanup_message = _harness_outcomes.guard_orphan_cleanup_message
_rss_record_payload = _harness_outcomes.rss_record_payload
_guarded_command_status = _harness_outcomes.guarded_command_status


def memory_violation_payload(result: object) -> dict[str, object] | None:
    """A guard's memory violation with the limit it crossed and the trees
    that held the memory, or None. A refusal's text reads it
    (``proof_plan._guard_closure_failure``), so the stop explains itself.
    """
    record = _rss_record_payload(getattr(result, "violation", None))
    if record is None:
        # A nested guard stopped the child; its record names the numbers.
        nested = getattr(result, "nested_violation", None)
        return None if nested is None else dict(nested)
    limits = getattr(result, "limit_at_violation", None)
    if limits is not None:
        tree = record["scope"] == "process_tree"
        record["limit_gb"] = (
            limits.max_total_rss_gb if tree else limits.max_process_rss_gb
        )
        budget = limits.adaptive_budget
        record["limit_source"] = "fixed" if budget is None else budget.source
    record["elapsed_s"] = getattr(result, "child_elapsed_s", None)
    record["trees"] = [
        _rss_record_payload(tree) for tree in getattr(result, "violation_trees", ())
    ]
    return record


def _github_context_payload(env: Mapping[str, str]) -> dict[str, str] | None:
    keys = (
        "GITHUB_WORKFLOW",
        "GITHUB_JOB",
        "GITHUB_RUN_ID",
        "GITHUB_RUN_ATTEMPT",
        "GITHUB_SHA",
        "GITHUB_REF",
    )
    payload = {key: env[key] for key in keys if env.get(key)}
    return payload or None


def _command_profile_mode(env: Mapping[str, str]) -> str:
    raw = env.get("MOLT_GUARD_PROFILE", "").strip().lower()
    if raw in FALSE_VALUES:
        return "off"
    if env.get("MOLT_GUARD_PROFILE_LOG", "").strip():
        return "all"
    if raw in {"1", "all", "always", "true", "yes", "on"}:
        return "all"
    if raw in {"incident", "incidents", "failure", "failures"}:
        return "incident"
    return "incident"


def _guard_repro_payload(
    *,
    command: Sequence[str],
    cwd: str | Path | None,
    env: Mapping[str, str] | None,
    limits: HarnessMemoryLimits,
    timeout: float | None,
    prefix: str,
    environ: Mapping[str, str] | None = None,
    max_global_rss_kb: int | None = None,
    operation_role: str | None = None,
) -> dict[str, object]:
    try:
        payload = memory_guard.repro_context_payload(
            command=command,
            cwd=cwd,
            environ=_effective_env(env) if environ is None else environ,
            max_process_rss_kb=limits.max_process_rss_kb,
            max_total_rss_kb=limits.max_total_rss_kb,
            max_global_rss_kb=(
                limits.max_global_rss_kb
                if max_global_rss_kb is None
                else max_global_rss_kb
            ),
            child_rlimit_kb=limits.current_child_rlimit_kb(env),
            timeout_s=timeout,
            poll_interval_s=limits.poll_interval,
            summary_json=None,
        )
    except BaseException as error:
        # Repro enrichment is secondary evidence. A platform snapshot failure
        # must be recorded but can never replace the timeout/signal/RSS result
        # that caused enrichment to run.
        error_payload: dict[str, object] = {
            "schema": REPRO_ERROR_SCHEMA,
            "prefix": require_guard_stem(prefix) or "MOLT",
            "error_type": type(error).__name__,
            "error": str(error)[:1000],
        }
        if operation_role is not None:
            error_payload["operation_role"] = operation_role
        return error_payload
    payload["prefix"] = require_guard_stem(prefix) or "MOLT"
    if operation_role is not None:
        payload["operation_role"] = operation_role
    return payload


def _guard_repro_message(
    *,
    command: Sequence[str],
    cwd: str | Path | None,
    env: Mapping[str, str] | None,
    limits: HarnessMemoryLimits,
    timeout: float | None,
    prefix: str,
    operation_role: str | None = None,
    record: tuple[str, Mapping[str, object]] | None = None,
) -> str:
    """The incident's repro line: the record it was written to, or, when no
    record holds it, the whole context inline so it is never lost."""
    if record is not None:
        locator, payload = record
        text = repro_context_text(payload, record=locator)
        return f"memory_guard: repro context: {text}\n"
    payload = _guard_repro_payload(
        command=command,
        cwd=cwd,
        env=env,
        limits=limits,
        timeout=timeout,
        prefix=prefix,
        operation_role=operation_role,
    )
    return f"memory_guard: repro context: {memory_guard.repro_context_line(payload)}\n"


def _append_guarded_command_profile(
    *,
    command: Sequence[str],
    prefix: str,
    cwd: str | Path | None,
    env: Mapping[str, str] | None,
    limits: HarnessMemoryLimits,
    returncode: int,
    elapsed_s: float | None,
    child_elapsed_s: float | None,
    cleanup_elapsed_s: float | None,
    sampling_telemetry: memory_guard.GuardSamplingTelemetry | None,
    timeout_s: float | None,
    violation: memory_guard.RssViolation | None,
    timed_out: bool,
    limit_at_violation: ResolvedMemoryLimits | None,
    orphaned_process_groups: Sequence[int],
    peak: memory_guard.RssViolation | None = None,
    peak_total: memory_guard.RssViolation | None = None,
    cargo_incremental_quarantine: (
        memory_guard.CargoIncrementalQuarantine | None
    ) = None,
    child_process: memory_guard.GuardedChildProcess | None = None,
    owned_process_identities: Sequence[tuple[int, memory_guard.ProcessIdentity]] = (),
    termination_reports: Sequence[memory_guard.GuardTerminationReport] = (),
    guard_signal: int | None = None,
    peak_job_commit_bytes: int | None = None,
    worker_peaks: WorkerPeakSummary | None = None,
    windows_job_cleanup: memory_guard.WindowsJobCleanup | None = None,
    temporary_artifacts: Mapping[str, object] | None = None,
    child_returncode: int | None = None,
    infrastructure_failure: memory_guard.GuardInfrastructureFailure | None = None,
    operation_role: str | None = None,
    cancelled: bool = False,
    descendants_closed: bool = False,
    name_incident: bool = False,
    stdout_tail: str | bytes | None = None,
    stderr_tail: str | bytes | None = None,
    child_cpu_seconds: float | None = None,
) -> tuple[Path, str | None, tuple[str, Mapping[str, object]] | None]:
    """Append one profile event; return its log, any write error, and the
    repro record it holds (``(locator, payload)``) when it holds one."""
    source = _effective_env(env)
    path = command_profile_log_path(source)
    max_bytes = _max_bytes_from_mb(
        _env_float(
            source,
            ["MOLT_GUARD_PROFILE_MAX_MB"],
            default=DEFAULT_COMMAND_PROFILE_MAX_MB,
        )
    )
    exit_signal = (
        None
        if violation is not None or timed_out or guard_signal is not None or cancelled
        else memory_guard.exit_signal_payload(returncode)
    )
    guard_signal_payload = (
        None
        if guard_signal is None
        else memory_guard.exit_signal_payload(128 + guard_signal)
    )
    status = _guarded_command_status(
        returncode=returncode,
        violation=violation,
        timed_out=timed_out,
        orphaned_process_groups=orphaned_process_groups,
        guard_signal=guard_signal,
        infrastructure_failure=infrastructure_failure,
        cancelled=cancelled,
    )
    mode = _command_profile_mode(source)
    if mode == "off" or (mode == "incident" and status == "pass"):
        return path, None, None
    payload: dict[str, object] = {
        "schema_version": "1.0",
        "event": "guarded_command_profile",
        "recorded_at": _utc_timestamp(),
        "prefix": require_guard_stem(prefix) or "MOLT",
        "session_id": source.get("MOLT_SESSION_ID", ""),
        "cwd": str(Path(cwd).expanduser() if cwd is not None else Path.cwd()),
        "command": list(command),
        "returncode": returncode,
        "child_returncode": child_returncode,
        "infrastructure_failure": memory_guard.infrastructure_failure_payload(
            infrastructure_failure
        ),
        "status": status,
        "elapsed_s": None if elapsed_s is None else round(elapsed_s, 6),
        "child_elapsed_s": child_elapsed_s,
        "cleanup_elapsed_s": cleanup_elapsed_s,
        "sampling_telemetry": _reporting.sampling_telemetry_payload(sampling_telemetry),
        "memory_guard": limits_summary(limits),
        "memory_guard_enabled": limits.enabled,
        "timed_out": timed_out,
        "cancelled": cancelled,
        "descendants_closed": descendants_closed,
        "violation": _rss_record_payload(violation),
        "peak": _rss_record_payload(peak),
        "peak_total": _rss_record_payload(peak_total),
        "peak_job_commit_bytes": peak_job_commit_bytes,
        "worker_peaks": None if worker_peaks is None else worker_peaks.json_payload(),
        "windows_job_cleanup": memory_guard.windows_job_cleanup_payload(
            windows_job_cleanup
        ),
        "temporary_artifacts": (
            None if temporary_artifacts is None else dict(temporary_artifacts)
        ),
        "orphaned_process_groups": list(orphaned_process_groups),
        "child_process": memory_guard.guarded_child_process_payload(child_process),
        "owned_process_identities": memory_guard.process_identities_payload(
            owned_process_identities
        ),
        "termination_reports": memory_guard.termination_reports_payload(
            termination_reports
        ),
        "cargo_incremental_quarantine": (
            memory_guard._cargo_incremental_quarantine_payload(
                cargo_incremental_quarantine
            )
        ),
        "limit_at_violation": (
            None
            if limit_at_violation is None
            else memory_guard.memory_limits_payload(limit_at_violation)
        ),
        "exit_signal": exit_signal,
        "guard_signal": guard_signal_payload,
    }
    if operation_role is not None:
        payload["operation_role"] = operation_role
    payload["child_cpu_seconds"] = child_cpu_seconds
    if name_incident:
        for name, value in (("stdout_tail", stdout_tail), ("stderr_tail", stderr_tail)):
            tail = value[-8192:] if value else ""
            payload[name] = (
                tail.decode("utf-8", errors="replace")
                if isinstance(tail, bytes)
                else tail
            )
    if status != "pass":
        payload["repro"] = _guard_repro_payload(
            command=command,
            cwd=cwd,
            env=env,
            limits=limits,
            timeout=timeout_s,
            prefix=prefix,
            operation_role=operation_role,
            environ=source,
            max_global_rss_kb=(
                limit_at_violation.max_global_rss_kb
                if limit_at_violation is not None
                and limit_at_violation.max_global_rss_kb is not None
                else limits.max_global_rss_kb
            ),
        )
    github_context = _github_context_payload(source)
    if github_context is not None:
        payload["github"] = github_context
    try:
        _append_jsonl(path, payload, max_bytes=max_bytes)
    except OSError as exc:
        return (
            path,
            f"memory_guard: command profile write failed: path={path} error={exc}\n",
            None,
        )
    repro = payload.get("repro")
    # Only an incident the stream names gets its own record; a plain nonzero
    # exit stays in the profile log alone.
    if not name_incident or not isinstance(repro, Mapping):
        return path, None, None
    try:
        incident = _write_incident_record(command_profile_incident_dir(path), payload)
    except OSError as exc:
        return (
            path,
            f"memory_guard: incident record write failed: error={exc}\n",
            None,
        )
    return path, None, (str(incident), repro)


def _repo_sentinel_repro_payload(
    *,
    command: str,
    cwd: str | Path | None,
    env: Mapping[str, str] | None,
    limits: HarnessMemoryLimits,
    resolved_limits: ResolvedMemoryLimits,
    label: str,
    accounted_rss_kb: int,
    timeout_s: float | None = None,
) -> dict[str, object]:
    command_payload = [command] if command else list(sys.argv)
    payload = memory_guard.repro_context_payload(
        command=command_payload,
        cwd=cwd,
        environ=_effective_env(env),
        max_process_rss_kb=resolved_limits.max_process_rss_kb,
        max_total_rss_kb=resolved_limits.max_total_rss_kb,
        max_global_rss_kb=resolved_limits.max_global_rss_kb,
        child_rlimit_kb=limits.current_child_rlimit_kb(
            env,
            accounted_rss_kb=accounted_rss_kb,
        ),
        timeout_s=timeout_s,
        poll_interval_s=limits.poll_interval,
        summary_json=None,
    )
    payload["sentinel_label"] = label
    return payload


@contextlib.contextmanager
def _auto_repo_sentinel(
    *,
    prefix: str,
    env: Mapping[str, str] | None,
    limits: HarnessMemoryLimits,
) -> Iterator[RepoProcessMemorySentinel | None]:
    if _sentinel_active() or _external_repo_sentinel_active(prefix, env):
        yield None
        return
    label = f"{_label_from_prefix(prefix)}_command"
    with repo_process_sentinel(
        repo_root=_REPO_ROOT,
        artifact_root=_artifact_root_from_env(env),
        label=label,
        limits=limits,
        # Automatic command guards already own the direct child process tree via
        # memory_guard.run_guarded. Broad repo draining on context exit can
        # SIGTERM unrelated concurrent builds that appeared after the baseline.
        drain_on_exit=False,
        drain_until_clean_sec=0.1,
        drain_max_runtime_sec=2.0,
        suppress_auto_guard=False,
    ) as sentinel:
        yield sentinel


def _bound_git_transfer(
    command: Sequence[str],
    *,
    cwd: str | os.PathLike[str] | None,
    env: Mapping[str, str] | None,
    capture_output: bool,
) -> tuple[Sequence[str], Mapping[str, str] | None, float | None]:
    """Bound a Git transfer by its progress (tools/git_transfer.py).

    Every guarded command passes through here, so every Git transfer a tool
    starts through CommandExecutor, the harness or HarnessExecutionContext
    gets the one bound, whichever tool started it.
    """
    transfer = git_transfer.bound_for_guard(
        command, cwd=cwd, env=env, capture_output=capture_output
    )
    if transfer is None:
        return command, env, None
    bounded_env: Mapping[str, str] = (
        ProcessEnvironment(transfer.env, rule=env.rule)
        if isinstance(env, ProcessEnvironment)
        else transfer.env
    )
    return transfer.argv, bounded_env, transfer.no_output_timeout


def guarded_completed_process(
    command: Sequence[str],
    *,
    prefix: str,
    cwd: str | Path | None = None,
    logical_cwd: str | Path | None = None,
    env: Mapping[str, str] | None = None,
    input: str | None = None,
    capture_output: bool = True,
    pipe_output: bool = False,
    stdout_capture_path: str | Path | None = None,
    stderr_capture_path: str | Path | None = None,
    capture_tail_bytes: int | None = None,
    capture_limit_bytes: int | None = None,
    text: bool = True,
    timeout: float | None = None,
    limits: HarnessMemoryLimits | None = None,
    stream: str = "",
    cleanup_orphans: bool | None = None,
    progress_label: str | None = None,
    encoding: str = "utf-8",
    errors: str = "replace",
    operation_role: str | None = None,
    on_spawn: Callable[[int], None] | None = None,
    cancellation_requested: Callable[[], bool] | None = None,
    closure_progress: Callable[[str], None] | None = None,
    running_summary_json: str | None = None,
    running_summary_environ: Mapping[str, str] | None = None,
    sampling_scope: str = "global",
    memory_lease: memory_guard.MemoryLease | None = None,
    deadline_clock: Callable[[], float] | None = None,
    memory_cgroup: GateCgroup | None = None,
) -> GuardedCompletedProcess:
    """``memory_lease`` replaces the limits from ``env``: the kill limit is the
    lease's block budget, fixed, and its ledger decides a block overrun. The
    child runs inside ``memory_cgroup``, where the kernel stops it at that limit
    and the guard only observes."""
    requested_argv = tuple(command)
    command, env, no_output_timeout = _bound_git_transfer(
        command, cwd=cwd, env=env, capture_output=capture_output
    )
    env = memory_guard.test_custody_launch_env(command, environ=env, cwd=cwd)
    env, _cargo_policies = cargo_subprocess_environment(command, env, cwd=cwd)
    resolved_limits = limits or limits_from_env(prefix, env)
    # Resolve a relative path-bearing interpreter against the parent cwd before
    # memory_guard.run_guarded hands it to the child spawn boundary.
    command = memory_guard._resolve_relative_executable(command)
    # Suite sentinels own suite-wide observation. Each command still owns its
    # isolated descendant tree and must close that tree before retiring scratch.
    cleanup_tracked_orphans = True if cleanup_orphans is None else cleanup_orphans
    leased_limits: dict[str, Any] = (
        {
            "max_rss_kb": memory_lease.ledger.budget_kb,
            "max_total_rss_kb": memory_lease.ledger.budget_kb,
            "child_rlimit_kb": memory_lease.child_rlimit_kb(),
            "adaptive_budget_provider": memory_lease.budget,
            "dynamic_process_rss": True,
            "dynamic_total_rss": True,
        }
        if memory_lease is not None
        else {
            "max_rss_kb": resolved_limits.max_process_rss_kb,
            "max_total_rss_kb": resolved_limits.max_total_rss_kb,
            "child_rlimit_kb": resolved_limits.current_child_rlimit_kb(env),
            "adaptive_budget_provider": lambda accounted: (
                memory_guard.adaptive_memory_budget(
                    resolved_limits.adaptive_prefix,
                    _effective_env(env),
                    accounted_rss_kb=accounted,
                )
            ),
            "dynamic_process_rss": resolved_limits.dynamic_process_rss,
            "dynamic_total_rss": resolved_limits.dynamic_total_rss,
        }
    )
    sentinel_limits = resolved_limits
    if memory_lease is not None:
        # The repository sentinel stops at the lease's limit too, fixed.
        lease_gb = memory_lease.ledger.budget_kb / (1024 * 1024)
        sentinel_limits = replace(
            resolved_limits,
            max_process_rss_gb=lease_gb,
            max_total_rss_gb=lease_gb,
            dynamic_process_rss=False,
            dynamic_total_rss=False,
        )
    sentinel_context = (
        contextlib.nullcontext(None)
        # The kernel holds a tree in ``memory_cgroup`` and every other lease.
        if sampling_scope == "owned_tree" or memory_cgroup is not None
        else _auto_repo_sentinel(prefix=prefix, env=env, limits=sentinel_limits)
    )
    with sentinel_context:
        default_progress_label = (
            f"memory_guard: {require_guard_stem(prefix)}"
            f"{f' {operation_role}' if operation_role else ''} guarded command"
        )
        active_progress_label = (
            progress_label
            if progress_label is not None
            else (default_progress_label if not capture_output else None)
        )
        keepalive_interval = (
            _subprocess_keepalive_interval_secs(env, prefix=prefix)
            if active_progress_label is not None
            else None
        )
        guarded = memory_guard.run_guarded(
            list(command),
            **leased_limits,
            poll_interval=resolved_limits.poll_interval,
            cwd=cwd,
            logical_cwd=logical_cwd,
            env=env,
            timeout=timeout,
            capture_output=capture_output,
            pipe_output=pipe_output,
            stdout_capture_path=stdout_capture_path,
            stderr_capture_path=stderr_capture_path,
            capture_tail_bytes=capture_tail_bytes,
            **(
                {}
                if capture_limit_bytes is None
                else {"capture_limit_bytes": capture_limit_bytes}
            ),
            input=input,
            stream=stream,
            text=text,
            cleanup_orphans=cleanup_tracked_orphans,
            progress_label=active_progress_label,
            keepalive_interval=keepalive_interval,
            encoding=encoding,
            errors=errors,
            on_spawn=on_spawn,
            cancellation_requested=cancellation_requested,
            closure_progress=closure_progress,
            running_summary_json=running_summary_json,
            running_summary_environ=running_summary_environ,
            running_summary_max_global_rss_kb=resolved_limits.max_global_rss_kb,
            no_output_timeout=no_output_timeout,
            deadline_clock=deadline_clock,
            **({} if memory_cgroup is None else {"memory_cgroup": memory_cgroup}),
        )
    stderr: str | bytes = guarded.stderr or ("" if text else b"")
    incident_at = _utc_timestamp()
    if guarded.violation is not None:
        stderr = memory_guard._append_guard_message(
            stderr,
            _guard_stderr_message(
                guarded.violation,
                resolved_limits,
                guarded.limit_at_violation,
                prefix=prefix,
                elapsed_s=guarded.elapsed_s,
                killed_at=incident_at,
            ),
            text=text,
        )
        if guarded.guard_signal is not None:
            stderr = memory_guard._append_guard_message(
                stderr,
                _guard_parent_signal_message(
                    guarded.guard_signal,
                    elapsed_s=guarded.elapsed_s,
                    observed_at=incident_at,
                    primary_reason="rss_limit_exceeded",
                ),
                text=text,
            )
    elif guarded.timed_out:
        stderr = memory_guard._append_guard_message(
            stderr,
            _guard_timeout_message(
                prefix=prefix,
                timeout=timeout,
                elapsed_s=guarded.elapsed_s,
                killed_at=incident_at,
            ),
            text=text,
        )
        if guarded.guard_signal is not None:
            stderr = memory_guard._append_guard_message(
                stderr,
                _guard_parent_signal_message(
                    guarded.guard_signal,
                    elapsed_s=guarded.elapsed_s,
                    observed_at=incident_at,
                    primary_reason="timeout",
                ),
                text=text,
            )
    elif guarded.guard_signal is not None:
        stderr = memory_guard._append_guard_message(
            stderr,
            _guard_parent_signal_message(
                guarded.guard_signal,
                elapsed_s=guarded.elapsed_s,
                observed_at=incident_at,
            ),
            text=text,
        )
    elif not guarded.cancelled:
        stderr = memory_guard._append_guard_message(
            stderr,
            _guard_exit_signal_message(
                guarded.returncode,
                elapsed_s=guarded.elapsed_s,
                observed_at=incident_at,
            ),
            text=text,
        )
    if guarded.orphaned_process_groups:
        stderr = memory_guard._append_guard_message(
            stderr,
            _guard_orphan_cleanup_message(
                guarded.orphaned_process_groups,
                elapsed_s=guarded.elapsed_s,
                killed_at=incident_at,
            ),
            text=text,
        )
    incident = (
        guarded.violation is not None
        or guarded.timed_out
        or bool(guarded.orphaned_process_groups)
        or guarded.guard_signal is not None
        or guarded.infrastructure_failure is not None
        or memory_guard.exit_signal_payload(guarded.returncode) is not None
    )
    _profile_path, profile_error, profile_record = _append_guarded_command_profile(
        name_incident=incident,
        stdout_tail=guarded.stdout,
        stderr_tail=guarded.stderr,
        child_cpu_seconds=guarded.child_cpu_seconds,
        command=command,
        prefix=prefix,
        cwd=cwd,
        env=env,
        limits=resolved_limits,
        returncode=guarded.returncode,
        elapsed_s=guarded.elapsed_s,
        child_elapsed_s=guarded.child_elapsed_s,
        cleanup_elapsed_s=guarded.cleanup_elapsed_s,
        sampling_telemetry=guarded.sampling_telemetry,
        timeout_s=timeout,
        violation=guarded.violation,
        timed_out=guarded.timed_out,
        limit_at_violation=guarded.limit_at_violation,
        orphaned_process_groups=guarded.orphaned_process_groups,
        peak=guarded.peak,
        peak_total=guarded.peak_total,
        cargo_incremental_quarantine=guarded.cargo_incremental_quarantine,
        child_process=guarded.child_process,
        owned_process_identities=guarded.owned_process_identities,
        termination_reports=guarded.termination_reports,
        guard_signal=guarded.guard_signal,
        peak_job_commit_bytes=guarded.peak_job_commit_bytes,
        windows_job_cleanup=guarded.windows_job_cleanup,
        temporary_artifacts=guarded.temporary_artifacts,
        child_returncode=guarded.child_returncode,
        infrastructure_failure=guarded.infrastructure_failure,
        cancelled=guarded.cancelled,
        descendants_closed=guarded.descendants_closed,
        worker_peaks=guarded.worker_peaks,
        operation_role=operation_role,
    )
    if profile_error:
        stderr = memory_guard._append_guard_message(stderr, profile_error, text=text)
    if incident:
        stderr = memory_guard._append_guard_message(
            stderr,
            _guard_repro_message(
                command=command,
                cwd=cwd,
                env=env,
                limits=resolved_limits,
                timeout=timeout,
                prefix=prefix,
                operation_role=operation_role,
                record=profile_record,
            ),
            text=text,
        )
    return GuardedCompletedProcess(
        requested_argv,
        guarded.returncode,
        guarded.stdout,
        stderr,
        elapsed_s=guarded.elapsed_s,
        launched_argv=_launched_argv(command, guarded.child_process),
        child_elapsed_s=guarded.child_elapsed_s,
        cleanup_elapsed_s=guarded.cleanup_elapsed_s,
        violation=guarded.violation,
        child_cpu_seconds=guarded.child_cpu_seconds,
        peak=guarded.peak,
        peak_total=guarded.peak_total,
        timed_out=guarded.timed_out,
        limit_at_violation=guarded.limit_at_violation,
        violation_trees=guarded.violation_trees,
        peak_trees=guarded.peak_trees,
        orphaned_process_groups=guarded.orphaned_process_groups,
        cargo_incremental_quarantine=guarded.cargo_incremental_quarantine,
        child_process=guarded.child_process,
        owned_process_identities=guarded.owned_process_identities,
        termination_reports=guarded.termination_reports,
        guard_signal=guarded.guard_signal,
        peak_job_commit_bytes=guarded.peak_job_commit_bytes,
        windows_job_cleanup=guarded.windows_job_cleanup,
        temporary_artifacts=guarded.temporary_artifacts,
        child_returncode=guarded.child_returncode,
        infrastructure_failure=guarded.infrastructure_failure,
        child_stderr=guarded.child_stderr,
        sampling_telemetry=guarded.sampling_telemetry,
        sampling_interval_s=resolved_limits.poll_interval,
        cancelled=guarded.cancelled,
        descendants_closed=guarded.descendants_closed,
        worker_peaks=guarded.worker_peaks,
        output_stall_s=guarded.output_stall_s,
        dropped_output_bytes=guarded.dropped_output_bytes,
    )


def _subprocess_keepalive_interval_secs(
    env: Mapping[str, str] | None = None,
    *,
    prefix: str | None = None,
) -> float | None:
    source = _effective_env(env)
    normalized = require_guard_stem(prefix or "")
    names: list[str] = []
    if normalized:
        names.append(f"{normalized}_KEEPALIVE_SEC")
    names.append("MOLT_SUBPROCESS_KEEPALIVE_SEC")
    raw = ""
    for name in names:
        value = source.get(name)
        if value is not None:
            raw = value.strip()
            break
    if not raw:
        raw = "20"
    if raw.lower() in {"0", "off", "false", "no"}:
        return None
    try:
        value = float(raw)
    except ValueError:
        return 20.0
    return value if value > 0 else None


def _guard_output_bytes(value: str | bytes | None) -> bytes:
    if value is None:
        return b""
    if isinstance(value, bytes):
        return value
    return value.encode("utf-8", errors="replace")


def _append_guard_bytes(stderr: bytes, message: str) -> bytes:
    return stderr + message.encode("utf-8", errors="replace")


def guarded_completed_process_to_tempfiles(
    command: Sequence[str],
    *,
    prefix: str,
    input: bytes | None = None,
    cwd: str | os.PathLike[str] | None = None,
    env: Mapping[str, str] | None = None,
    timeout: float | None = None,
    progress_label: str | None = None,
    limits: HarnessMemoryLimits | None = None,
) -> subprocess.CompletedProcess[bytes]:
    """Run a guarded command while capturing stdout/stderr through temp files.

    This preserves the shared memory-guard contract for commands whose
    descendants may inherit stdout/stderr and keep pipe handles open after the
    direct child exits.
    """

    requested_argv = tuple(command)
    cwd = Path(cwd) if cwd is not None else None
    command, env, no_output_timeout = _bound_git_transfer(
        command, cwd=cwd, env=env, capture_output=True
    )
    env, _cargo_policies = cargo_subprocess_environment(command, env, cwd=cwd)
    resolved_limits = limits or limits_from_env(prefix, env)
    # Resolve a relative path-bearing executable against the parent cwd before
    # memory_guard.run_guarded hands it to the child spawn boundary.
    command = memory_guard._resolve_relative_executable(command)
    # A suite sentinel does not replace this command's descendant custody.
    cleanup_tracked_orphans = True
    with _auto_repo_sentinel(
        prefix=prefix,
        env=env,
        limits=resolved_limits,
    ):
        keepalive_interval = (
            _subprocess_keepalive_interval_secs(env, prefix=prefix)
            if progress_label is not None
            else None
        )
        guarded = memory_guard.run_guarded(
            list(command),
            max_rss_kb=resolved_limits.max_process_rss_kb,
            max_total_rss_kb=resolved_limits.max_total_rss_kb,
            poll_interval=resolved_limits.poll_interval,
            cwd=cwd,
            env=env,
            timeout=timeout,
            capture_output=True,
            child_rlimit_kb=resolved_limits.current_child_rlimit_kb(env),
            input=input,
            adaptive_budget_provider=(
                lambda accounted: memory_guard.adaptive_memory_budget(
                    resolved_limits.adaptive_prefix,
                    _effective_env(env),
                    accounted_rss_kb=accounted,
                )
            ),
            dynamic_process_rss=resolved_limits.dynamic_process_rss,
            dynamic_total_rss=resolved_limits.dynamic_total_rss,
            cleanup_orphans=cleanup_tracked_orphans,
            progress_label=progress_label,
            keepalive_interval=keepalive_interval,
            text=False,
            no_output_timeout=no_output_timeout,
        )
    stdout = _guard_output_bytes(guarded.stdout)
    stderr = _guard_output_bytes(guarded.stderr)
    incident_at = _utc_timestamp()
    if guarded.violation is not None:
        stderr = _append_guard_bytes(
            stderr,
            _guard_stderr_message(
                guarded.violation,
                resolved_limits,
                guarded.limit_at_violation,
                prefix=prefix,
                elapsed_s=guarded.elapsed_s,
                killed_at=incident_at,
            ),
        )
        if guarded.guard_signal is not None:
            stderr = _append_guard_bytes(
                stderr,
                _guard_parent_signal_message(
                    guarded.guard_signal,
                    elapsed_s=guarded.elapsed_s,
                    observed_at=incident_at,
                    primary_reason="rss_limit_exceeded",
                ),
            )
    elif guarded.timed_out:
        stderr = _append_guard_bytes(
            stderr,
            _guard_timeout_message(
                prefix=prefix,
                timeout=timeout,
                elapsed_s=guarded.elapsed_s,
                killed_at=incident_at,
            ),
        )
        if guarded.guard_signal is not None:
            stderr = _append_guard_bytes(
                stderr,
                _guard_parent_signal_message(
                    guarded.guard_signal,
                    elapsed_s=guarded.elapsed_s,
                    observed_at=incident_at,
                    primary_reason="timeout",
                ),
            )
    elif guarded.guard_signal is not None:
        stderr = _append_guard_bytes(
            stderr,
            _guard_parent_signal_message(
                guarded.guard_signal,
                elapsed_s=guarded.elapsed_s,
                observed_at=incident_at,
            ),
        )
    elif not guarded.cancelled:
        stderr = _append_guard_bytes(
            stderr,
            _guard_exit_signal_message(
                guarded.returncode,
                elapsed_s=guarded.elapsed_s,
                observed_at=incident_at,
            ),
        )
    if guarded.orphaned_process_groups:
        stderr = _append_guard_bytes(
            stderr,
            _guard_orphan_cleanup_message(
                guarded.orphaned_process_groups,
                elapsed_s=guarded.elapsed_s,
                killed_at=incident_at,
            ),
        )
    incident = (
        guarded.violation is not None
        or guarded.timed_out
        or bool(guarded.orphaned_process_groups)
        or guarded.guard_signal is not None
        or guarded.infrastructure_failure is not None
        or memory_guard.exit_signal_payload(guarded.returncode) is not None
    )
    _profile_path, profile_error, profile_record = _append_guarded_command_profile(
        name_incident=incident,
        stdout_tail=guarded.stdout,
        stderr_tail=guarded.stderr,
        child_cpu_seconds=guarded.child_cpu_seconds,
        command=command,
        prefix=prefix,
        cwd=cwd,
        env=env,
        limits=resolved_limits,
        returncode=guarded.returncode,
        elapsed_s=guarded.elapsed_s,
        child_elapsed_s=guarded.child_elapsed_s,
        cleanup_elapsed_s=guarded.cleanup_elapsed_s,
        sampling_telemetry=guarded.sampling_telemetry,
        timeout_s=timeout,
        violation=guarded.violation,
        timed_out=guarded.timed_out,
        limit_at_violation=guarded.limit_at_violation,
        orphaned_process_groups=guarded.orphaned_process_groups,
        peak=guarded.peak,
        peak_total=guarded.peak_total,
        cargo_incremental_quarantine=guarded.cargo_incremental_quarantine,
        child_process=guarded.child_process,
        owned_process_identities=guarded.owned_process_identities,
        termination_reports=guarded.termination_reports,
        guard_signal=guarded.guard_signal,
        peak_job_commit_bytes=guarded.peak_job_commit_bytes,
        windows_job_cleanup=guarded.windows_job_cleanup,
        temporary_artifacts=guarded.temporary_artifacts,
        child_returncode=guarded.child_returncode,
        infrastructure_failure=guarded.infrastructure_failure,
        cancelled=guarded.cancelled,
        descendants_closed=guarded.descendants_closed,
        worker_peaks=guarded.worker_peaks,
    )
    if profile_error:
        stderr = _append_guard_bytes(stderr, profile_error)
    if incident:
        stderr = _append_guard_bytes(
            stderr,
            _guard_repro_message(
                command=command,
                cwd=cwd,
                env=env,
                limits=resolved_limits,
                timeout=timeout,
                prefix=prefix,
                record=profile_record,
            ),
        )
    return GuardedCompletedProcess(
        requested_argv,
        guarded.returncode,
        stdout,
        stderr,
        elapsed_s=guarded.elapsed_s,
        launched_argv=_launched_argv(command, guarded.child_process),
        child_cpu_seconds=guarded.child_cpu_seconds,
        child_elapsed_s=guarded.child_elapsed_s,
        cleanup_elapsed_s=guarded.cleanup_elapsed_s,
        violation=guarded.violation,
        peak=guarded.peak,
        peak_total=guarded.peak_total,
        timed_out=guarded.timed_out,
        limit_at_violation=guarded.limit_at_violation,
        violation_trees=guarded.violation_trees,
        peak_trees=guarded.peak_trees,
        orphaned_process_groups=guarded.orphaned_process_groups,
        cargo_incremental_quarantine=guarded.cargo_incremental_quarantine,
        child_process=guarded.child_process,
        owned_process_identities=guarded.owned_process_identities,
        termination_reports=guarded.termination_reports,
        guard_signal=guarded.guard_signal,
        peak_job_commit_bytes=guarded.peak_job_commit_bytes,
        windows_job_cleanup=guarded.windows_job_cleanup,
        temporary_artifacts=guarded.temporary_artifacts,
        child_returncode=guarded.child_returncode,
        infrastructure_failure=guarded.infrastructure_failure,
        child_stderr=(
            None
            if guarded.child_stderr is None
            else _guard_output_bytes(guarded.child_stderr)
        ),
        sampling_telemetry=guarded.sampling_telemetry,
        sampling_interval_s=resolved_limits.poll_interval,
        cancelled=guarded.cancelled,
        descendants_closed=guarded.descendants_closed,
        worker_peaks=guarded.worker_peaks,
    )


def batch_process_group_kwargs(
    limits: HarnessMemoryLimits | None = None,
    *,
    env: Mapping[str, str] | None = None,
) -> ProcessGroupKwargs:
    resolved_limits = limits or limits_from_env(None, env)
    if os.name == "nt":
        return detached_process_group_kwargs(
            windows=True,
            subprocess_module=subprocess,
        )
    if os.name != "posix":
        return {}
    kwargs: ProcessGroupKwargs = {"start_new_session": True}
    preexec = memory_guard.child_rss_limit_preexec(
        resolved_limits.current_child_rlimit_kb(env)
    )
    if preexec is not None:
        kwargs["preexec_fn"] = preexec
    return kwargs


def force_close_process_group(proc: subprocess.Popen[str]) -> None:
    if proc.poll() is not None:
        return
    tracker = memory_guard.ProcessTreeTracker(proc.pid)
    samples = memory_guard.sample_processes()
    watched = tracker.update(samples)
    memory_guard.terminate_watched_processes(
        proc.pid,
        samples=samples,
        watched=watched,
        grace=0.25,
        root_owned=True,
    )
    deadline = time.monotonic() + 1.0
    while time.monotonic() < deadline:
        if proc.poll() is not None:
            return
        time.sleep(0.05)
    samples = memory_guard.sample_processes()
    watched = tracker.update(samples)
    memory_guard.terminate_watched_processes(
        proc.pid,
        samples=samples,
        watched=watched,
        grace=0.0,
        root_owned=True,
    )
    with contextlib.suppress(subprocess.TimeoutExpired):
        proc.wait(timeout=0.5)


class RepoProcessMemorySentinel:
    def __init__(
        self,
        *,
        repo_root: Path,
        artifact_root: Path,
        label: str,
        limits: HarnessMemoryLimits,
        drain_on_exit: bool = True,
        drain_grace_sec: float = 0.25,
        drain_until_clean_sec: float = 0.3,
        drain_max_runtime_sec: float = 5.0,
        suppress_auto_guard: bool = True,
        scope_to_current_tree: bool = True,
        on_scan: Callable[
            [
                Sequence[process_sentinel.ProcessGroup],
                ResolvedMemoryLimits,
                float,
            ],
            None,
        ]
        | None = None,
        on_violation: Callable[
            [
                process_sentinel.SentinelViolation,
                ResolvedMemoryLimits,
                Mapping[str, object],
            ],
            None,
        ]
        | None = None,
    ) -> None:
        self._repo_root = repo_root
        self._artifact_root = artifact_root
        self._label = label
        self._limits = limits
        self._drain_on_exit = drain_on_exit
        self._drain_grace_sec = max(0.0, drain_grace_sec)
        self._drain_until_clean_sec = max(0.0, drain_until_clean_sec)
        self._drain_max_runtime_sec = max(0.0, drain_max_runtime_sec)
        self._suppress_auto_guard = suppress_auto_guard
        self._scope_to_current_tree = scope_to_current_tree
        self._on_scan = on_scan
        self._on_violation = on_violation
        self._stop = threading.Event()
        # Guards trip/kill authority: exit sets _stop under it, and a scan acts
        # on violations only while holding it with _stop clear.
        self._authority = threading.Lock()
        # Set while an owner fakes process data in this process (unit tests
        # that patch sampling): the background scan neither reads nor acts.
        self._paused = threading.Event()
        self._thread: threading.Thread | None = None
        # Bound here, before any scan thread exists, so that thread never runs
        # an import. A test may clear ``molt.*`` from sys.modules; an import on
        # this thread would load the real package into the middle of that test.
        from molt import backend_daemon_suite_custody

        self._suite_custody: ModuleType = backend_daemon_suite_custody
        self._daemon_suite_lease = None
        self._daemon_suite_scope = contextlib.ExitStack()
        self._tree_tracker = memory_guard.ProcessTreeTracker(os.getpid())
        self._sample_observed_at_ns: int | None = None
        self._custody_lineage: frozenset[int] | None = None
        self._suite_adopted_pids: set[int] = set()
        self._baseline_pgids: set[int] = set()
        self._observed_process_identities: dict[int, memory_guard.ProcessIdentity] = {}
        self._terminated_pgids: set[int] = set()
        self._protected_pgids_recorded: set[int] = set()
        self._suite_trips: tuple[_harness_outcomes.SuiteRssTrip, ...] = ()
        self.tripped = False
        self.infrastructure_failure: memory_guard.GuardInfrastructureFailure | None = (
            None
        )
        self._started_monotonic = time.monotonic()
        self._started_at = _utc_timestamp()
        self.events_path = artifact_root / "memory_guard" / f"{label}_sentinel.jsonl"

    def __enter__(self) -> "RepoProcessMemorySentinel":
        if self._suppress_auto_guard:
            _note_auto_sentinel_suppressor_entered()
        try:
            self._started_monotonic = time.monotonic()
            self._started_at = _utc_timestamp()
            if self._drain_on_exit and self._suppress_auto_guard:
                self._daemon_suite_lease = self._daemon_suite_scope.enter_context(
                    self._suite_custody.daemon_suite_scope(
                        project_root=self._repo_root,
                        environ=os.environ,
                        close_timeout=max(7.0, self._drain_max_runtime_sec),
                    )
                )
            if self._drain_on_exit:
                # Only the exit drain reads the baseline. A sentinel that does
                # not drain takes no census until its first scan.
                self._baseline_pgids = self._current_group_pgids()
            self._thread = threading.Thread(
                target=self._run,
                name=f"{self._label}-memory-sentinel",
                daemon=True,
            )
            self._thread.start()
            return self
        except Exception:
            try:
                self._daemon_suite_scope.close()
            finally:
                if self._suppress_auto_guard:
                    _note_auto_sentinel_suppressor_exited()
            raise

    def __exit__(self, exc_type: object, exc: object, tb: object) -> None:
        if self._tree_tracker.root_pid != os.getpid():
            return  # A fork child never drains its parent's suite.
        try:
            # A scan still in flight after the bounded join below must not
            # trip or kill once the guarded scope has closed.
            with self._authority:
                self._stop.set()
            if self._thread is not None:
                self._thread.join(timeout=max(0.5, self._limits.poll_interval * 2))
            try:
                self._daemon_suite_scope.close()
            finally:
                # A failed guardian must not bypass the suite's bounded drain.
                if self._drain_on_exit:
                    self.drain_new_processes()
        finally:
            if self._suppress_auto_guard:
                _note_auto_sentinel_suppressor_exited()

    @contextlib.contextmanager
    def paused(self) -> Iterator[None]:
        """Withhold scanning and kill authority while the process fakes its data.

        A scan already in flight finishes without acting on what it saw.
        """
        with self._authority:
            self._paused.set()
        try:
            yield
        finally:
            self._paused.clear()

    def _record(self, payload: dict[str, object]) -> None:
        payload.setdefault("label", self._label)
        payload.setdefault("ts", time.time())
        _append_jsonl(self.events_path, payload)

    def suite_trip_evidence(self) -> _harness_outcomes.SuiteTripEvidence | None:
        """Read a snapshot of the existing sentinel's typed incident observations."""
        trips, failure = self._suite_trips, self.infrastructure_failure
        if not trips and failure is None:
            return None
        return _harness_outcomes.SuiteTripEvidence(trips, failure, self.events_path)

    def _elapsed_s(self) -> float:
        return max(0.0, time.monotonic() - self._started_monotonic)

    def _owned_pids_from_samples(
        self,
        samples: Mapping[int, memory_guard.ProcessSample],
    ) -> set[int]:
        self._suite_adopted_pids = set()
        if not self._scope_to_current_tree:
            return set()
        # An owned receiver remains explicit custody through the fallback
        # drain, even after its scope restored the previous environment.
        if os.name != "posix" or (
            self._daemon_suite_lease is None
            and not os.environ.get("MOLT_BACKEND_DAEMON_SUITE_LEASE")
        ):
            self._tree_tracker.update(
                samples, observed_at_ns=self._sample_observed_at_ns
            )
            return {
                pid
                for pid in (self._tree_tracker.known_pids or set())
                if pid in samples
            }
        suite_custody = self._suite_custody
        if (
            self._daemon_suite_lease is not None
            and self._daemon_suite_lease.record["owner_pid"] == os.getpid()
        ):
            adopted = suite_custody.registered_groups(
                self._daemon_suite_lease.path,
                lease=self._daemon_suite_lease.record,
                samples=samples,
                acknowledge=False,
                wait_for_lock=False,
            )
        else:
            adopted = suite_custody.transferable_groups(
                os.environ,
                project_root=self._repo_root,
                samples=samples,
                acknowledge=False,
                wait_for_lock=False,
            )
        adopted_pids = {
            pid for _lease, _identity, members in adopted for pid in members
        }
        self._suite_adopted_pids = adopted_pids
        if self._daemon_suite_lease is not None:
            # The receiving suite explicitly observes adopted births even after
            # the short command that spawned the daemon has been reaped.
            assert self._tree_tracker.known_pids is not None
            assert self._tree_tracker.known_identities is not None
            for pid in adopted_pids:
                self._tree_tracker.known_pids.add(pid)
                self._tree_tracker.known_identities[pid] = (
                    memory_guard.process_identity(samples[pid])
                )
        self._tree_tracker.update(samples, observed_at_ns=self._sample_observed_at_ns)
        self._tree_tracker.cut_ancestry_at(
            {pid: memory_guard.process_identity(samples[pid]) for pid in adopted_pids},
            observed_at_ns=self._sample_observed_at_ns or time.monotonic_ns(),
        )
        known_pids = set(self._tree_tracker.known_pids or set())
        if self._daemon_suite_lease is None:
            known_pids.difference_update(adopted_pids)
        return {pid for pid in known_pids if pid in samples}

    def _termination_attribution(
        self,
        *,
        victim_pgid: int,
        victim_command: str,
        grace_sec: float,
        rss_triggered: bool,
        attempted: bool,
        claim_status: str,
    ) -> dict[str, object]:
        kill_scope = "current-tree" if self._scope_to_current_tree else "repo"
        payload: dict[str, object] = {
            "kill_scope": kill_scope,
            "victim_pgid": victim_pgid,
            "victim_command": victim_command,
            "owner_match_reason": (
                "current_process_tree" if self._scope_to_current_tree else "repo_scope"
            ),
            "scope_to_current_tree": self._scope_to_current_tree,
            "claim_status": claim_status,
            "termination": {
                "attempted": attempted,
                "signal": memory_guard.term_signal_payload(),
                "fallback_signal": memory_guard.fallback_kill_signal_payload(),
                "grace_sec": grace_sec,
                "rss_triggered": rss_triggered,
            },
        }
        session_id = os.environ.get("MOLT_SESSION_ID", "")
        if attempted:
            payload.update(
                {
                    "killer_label": self._label,
                    "killer_pid": os.getpid(),
                    "killer_session_id": session_id,
                }
            )
        else:
            payload.update(
                {
                    "observer_label": self._label,
                    "observer_pid": os.getpid(),
                    "observer_session_id": session_id,
                }
            )
        return payload

    def _run(self) -> None:
        # Pace each wait by the measured cost of the previous scan so a slow
        # process-table snapshot (Windows under build load) cannot pin this
        # thread at a ~100% sampling duty cycle and steal wall time from the
        # guarded workload. The configured poll interval stays the floor, so
        # cheap scans keep the exact configured cadence.
        wait_s = self._limits.poll_interval
        while not self._stop.wait(wait_s):
            if self._paused.is_set():
                continue
            scan_started = time.monotonic()
            self.scan_once()
            wait_s = memory_guard.paced_poll_interval(
                self._limits.poll_interval,
                time.monotonic() - scan_started,
            )

    def _notify_scan(
        self,
        groups: Sequence[process_sentinel.ProcessGroup],
        limits: ResolvedMemoryLimits,
    ) -> None:
        if self._on_scan is None:
            return
        try:
            self._on_scan(groups, limits, self._elapsed_s())
        except Exception as exc:  # noqa: BLE001
            self._record(
                {
                    "event": "repo_process_guard_callback_error",
                    "callback": "on_scan",
                    "error": str(exc),
                }
            )

    def _retain_trip_failure(
        self, message: str, *, error: BaseException | None = None
    ) -> None:
        previous = self.infrastructure_failure
        self.infrastructure_failure = memory_guard.GuardInfrastructureFailure(
            phase="rss_trip_evidence",
            details=(
                *(previous.details if previous is not None else ()),
                message,
                *getattr(error, "__notes__", ()),
            ),
        )

    def _notify_violation(
        self,
        violation: process_sentinel.SentinelViolation,
        limits: ResolvedMemoryLimits,
        payload: Mapping[str, object],
    ) -> None:
        if self._on_violation is None:
            return
        try:
            self._on_violation(violation, limits, payload)
        except Exception as exc:  # noqa: BLE001
            self._retain_trip_failure(
                f"suite RSS trip callback/publication failed: {exc}", error=exc
            )
            with contextlib.suppress(Exception):
                self._record(
                    {
                        "event": "repo_process_guard_callback_error",
                        "callback": "on_violation",
                        "error": str(exc),
                    }
                )

    def _current_groups(
        self,
        *,
        update_observed: bool = True,
    ) -> list[process_sentinel.ProcessGroup]:
        self._sample_observed_at_ns = time.monotonic_ns()
        if self._scope_to_current_tree:
            if self._custody_lineage is None:
                self._custody_lineage = _process_model.posix_custody_lineage(
                    os.getpid()
                )
            interest = self._suite_custody.sentinel_sampling_interest(
                os.environ,
                project_root=self._repo_root,
                receiver=self._daemon_suite_lease,
            )
            samples = memory_guard.sample_processes_custody(
                _process_model.CustodyInterest(
                    tree_pids=frozenset(self._tree_tracker.known_pids or ())
                    | interest.tree_pids,
                    exact_pids=self._custody_lineage | interest.exact_pids,
                )
            )
        else:
            samples = memory_guard.sample_processes()
        owned_pids = self._owned_pids_from_samples(samples)
        self._record_skipped_protected_groups(
            samples,
            within_pids=owned_pids if self._scope_to_current_tree else None,
        )
        known_process_identities = dict(self._observed_process_identities)
        groups = process_sentinel.process_groups(
            samples,
            root=self._repo_root,
            self_pid=os.getpid(),
            self_pgid=memory_guard._safe_getpgrp(),
            known_process_identities=known_process_identities,
            owned_pids=owned_pids if self._scope_to_current_tree else None,
        )
        if update_observed:
            for group in groups:
                for sample in group.samples:
                    self._observed_process_identities[sample.pid] = (
                        memory_guard.process_identity(sample)
                    )
        return groups

    def _record_skipped_protected_groups(
        self,
        samples: Mapping[int, memory_guard.ProcessSample],
        *,
        within_pids: set[int] | None,
    ) -> None:
        protected = process_sentinel.skipped_protected_process_groups(
            samples,
            root=self._repo_root,
            self_pid=os.getpid(),
            self_pgid=memory_guard._safe_getpgrp(),
            known_process_identities=self._observed_process_identities,
            within_pids=within_pids,
            host_control_plane_only=True,
        )
        for group in protected:
            if group.pgid in self._protected_pgids_recorded:
                continue
            self._protected_pgids_recorded.add(group.pgid)
            peak = group.peak
            self._record(
                {
                    "event": "repo_process_guard_protected_host_group",
                    "pgid": group.pgid,
                    "pids": group.pids,
                    "command": "" if peak is None else peak.command,
                    "guard_started_at": self._started_at,
                    "observed_at": _utc_timestamp(),
                    "elapsed_s": self._elapsed_s(),
                    "action": (
                        "excluded protected host/control-plane process group from "
                        "Molt repo process guard kill set"
                    ),
                }
            )

    def _current_group_pgids(self) -> set[int]:
        try:
            return {group.pgid for group in self._current_groups(update_observed=False)}
        except Exception as exc:  # noqa: BLE001
            self._record(
                {
                    "event": "repo_process_guard_baseline_error",
                    "error": str(exc),
                }
            )
            return set()

    def scan_once(self) -> None:
        try:
            groups = self._current_groups()
            accounted_rss_kb = sum(group.total_rss_kb for group in groups)
            current_limits = self._limits.current_memory_limits(
                accounted_rss_kb=accounted_rss_kb,
            )
            self._notify_scan(groups, current_limits)
            violations = process_sentinel.find_violations(
                groups,
                max_process_kb=current_limits.max_process_rss_kb,
                max_group_kb=current_limits.max_total_rss_kb
                if current_limits.max_total_rss_kb is not None
                else self._limits.max_total_rss_kb,
                max_global_kb=current_limits.max_global_rss_kb
                if current_limits.max_global_rss_kb is not None
                else self._limits.max_global_rss_kb,
            )
            if not violations:
                return
            with self._authority:
                if self._stop.is_set() or self._paused.is_set():
                    return
                self.tripped = True
                global_total_kb = sum(group.total_rss_kb for group in groups)
                active_pgids = [group.pgid for group in groups]
                for violation in violations:
                    claimed = False
                    if violation.pgid not in self._terminated_pgids:
                        claimed = _claim_terminated_pgid(violation.pgid)
                    claimed_at_ns = time.monotonic_ns() if claimed else None
                    claim_status = "claimed" if claimed else "already_claimed"
                    observed_at = _utc_timestamp()
                    if claimed:
                        action = (
                            "terminated process group to prevent orphaned Molt "
                            "subprocesses; inspect this JSONL event, child logs, and "
                            "guard limits before rerun"
                        )
                    else:
                        action = (
                            "process group was already claimed by another guard; inspect "
                            "the first matching guard event for kill details"
                        )
                    payload = {
                        "event": "repo_process_guard_tripped",
                        "observed_at_ns": self._sample_observed_at_ns,
                        "termination_claimed_at_ns": claimed_at_ns,
                        "custody_ancestry": self._tree_tracker.custody_ancestry_payload(
                            {sample.pid: sample for sample in violation.samples},
                            excluded_roots=self._suite_adopted_pids,
                        ),
                        "violation": process_sentinel.violation_payload(violation),
                        "limits": memory_guard.memory_limits_payload(current_limits),
                        "guard_started_at": self._started_at,
                        "observed_at": observed_at,
                        "elapsed_s": self._elapsed_s(),
                        "global_total_kb": global_total_kb,
                        "global_total_gb": global_total_kb / (1024 * 1024),
                        "active_pgids": active_pgids,
                        "repro": _repo_sentinel_repro_payload(
                            command=violation.command,
                            cwd=self._repo_root,
                            env=None,
                            limits=self._limits,
                            resolved_limits=current_limits,
                            label=self._label,
                            accounted_rss_kb=accounted_rss_kb,
                        ),
                        **self._termination_attribution(
                            victim_pgid=violation.pgid,
                            victim_command=violation.command,
                            grace_sec=0.25,
                            rss_triggered=True,
                            attempted=claimed,
                            claim_status=claim_status,
                        ),
                        "action": action,
                    }
                    if claimed:
                        payload["killed_at"] = observed_at
                    try:
                        self._record(payload)
                        if claimed:
                            trip = _harness_outcomes.suite_rss_trip_from_sentinel(
                                violation, payload
                            )
                            self._suite_trips = (*self._suite_trips, trip)
                    except Exception as exc:  # noqa: BLE001
                        self._retain_trip_failure(
                            f"suite RSS event publication failed: {exc}", error=exc
                        )
                    self._notify_violation(violation, current_limits, payload)
                    if not claimed:
                        continue
                    process_sentinel.terminate_group(
                        violation.pgid,
                        grace=0.25,
                        expected_identities=process_sentinel.process_group_expected_identities(
                            violation
                        ),
                    )
                    self._terminated_pgids.add(violation.pgid)
        except Exception as exc:  # noqa: BLE001
            if self.tripped:
                self._retain_trip_failure(
                    f"suite RSS trip handling failed: {exc}", error=exc
                )
            with contextlib.suppress(Exception):
                self._record(
                    {
                        "event": "repo_process_guard_error",
                        "error": str(exc),
                    }
                )

    def _new_groups(self) -> list[process_sentinel.ProcessGroup]:
        return [
            group
            for group in self._current_groups()
            if group.pgid not in self._baseline_pgids
        ]

    def drain_new_processes(self) -> int:
        drained = 0
        drained_pgids: set[int] = set()
        clean_since: float | None = None
        started = time.monotonic()
        while True:
            scan_started = time.monotonic()
            groups = self._new_groups()
            now = time.monotonic()
            if not groups:
                if self._drain_until_clean_sec <= 0:
                    return drained
                if clean_since is None:
                    clean_since = now
                if now - clean_since >= self._drain_until_clean_sec:
                    return drained
            else:
                clean_since = None
                accounted_rss_kb = sum(group.total_rss_kb for group in groups)
                current_limits = self._limits.current_memory_limits(
                    accounted_rss_kb=accounted_rss_kb,
                )
                for group in groups:
                    if (
                        group.pgid in drained_pgids
                        or group.pgid in self._terminated_pgids
                        or not _claim_terminated_pgid(group.pgid)
                    ):
                        continue
                    peak = group.peak
                    violation = process_sentinel.SentinelViolation(
                        pgid=group.pgid,
                        reason="drain_on_exit",
                        total_rss_kb=group.total_rss_kb,
                        peak_pid=None if peak is None else peak.pid,
                        peak_rss_kb=None if peak is None else peak.rss_kb,
                        pids=tuple(group.pids),
                        command="" if peak is None else peak.command,
                        samples=group.samples,
                        external_parent_pids=tuple(group.external_parent_pids),
                        oldest_elapsed_sec=group.oldest_elapsed_sec,
                        orphaned=group.is_orphaned,
                    )
                    self._record(
                        {
                            "event": "repo_process_guard_drained",
                            "violation": process_sentinel.violation_payload(violation),
                            "guard_started_at": self._started_at,
                            "killed_at": _utc_timestamp(),
                            "elapsed_s": self._elapsed_s(),
                            "repro": _repo_sentinel_repro_payload(
                                command=violation.command,
                                cwd=self._repo_root,
                                env=None,
                                limits=self._limits,
                                resolved_limits=current_limits,
                                label=self._label,
                                accounted_rss_kb=accounted_rss_kb,
                                timeout_s=self._drain_max_runtime_sec,
                            ),
                            **self._termination_attribution(
                                victim_pgid=violation.pgid,
                                victim_command=violation.command,
                                grace_sec=self._drain_grace_sec,
                                rss_triggered=False,
                                attempted=True,
                                claim_status="claimed",
                            ),
                            "action": (
                                "terminated process group left behind by the guarded "
                                "scope to prevent orphaned Molt subprocesses; inspect "
                                "child logs before rerun"
                            ),
                        }
                    )
                    process_sentinel.terminate_group(
                        group.pgid,
                        grace=self._drain_grace_sec,
                        expected_identities={
                            sample.pid: memory_guard.process_identity(sample)
                            for sample in group.samples
                        },
                    )
                    drained_pgids.add(group.pgid)
                    self._terminated_pgids.add(group.pgid)
                    drained += 1
            if (
                self._drain_max_runtime_sec > 0
                and now - started >= self._drain_max_runtime_sec
            ):
                if groups:
                    self._record(
                        {
                            "event": "repo_process_guard_drain_timeout",
                            "remaining_pgids": [group.pgid for group in groups],
                            "guard_started_at": self._started_at,
                            "observed_at": _utc_timestamp(),
                            "elapsed_s": self._elapsed_s(),
                            "action": (
                                "drain did not reach a clean process table before "
                                "its bounded timeout; inspect remaining process "
                                "groups and either stop them or raise the drain "
                                "window for this suite"
                            ),
                        }
                    )
                return drained
            time.sleep(
                memory_guard.paced_poll_interval(
                    self._limits.poll_interval,
                    time.monotonic() - scan_started,
                )
            )


def repo_process_sentinel(
    *,
    repo_root: Path,
    artifact_root: Path,
    label: str,
    limits: HarnessMemoryLimits | None = None,
    drain_on_exit: bool = True,
    drain_grace_sec: float = 0.25,
    drain_until_clean_sec: float = 0.3,
    drain_max_runtime_sec: float = 5.0,
    suppress_auto_guard: bool = True,
    scope_to_current_tree: bool = True,
    on_scan: Callable[
        [
            Sequence[process_sentinel.ProcessGroup],
            ResolvedMemoryLimits,
            float,
        ],
        None,
    ]
    | None = None,
    on_violation: Callable[
        [
            process_sentinel.SentinelViolation,
            ResolvedMemoryLimits,
            Mapping[str, object],
        ],
        None,
    ]
    | None = None,
) -> RepoProcessMemorySentinel:
    return RepoProcessMemorySentinel(
        repo_root=repo_root,
        artifact_root=artifact_root,
        label=label,
        limits=limits or limits_from_env(None),
        drain_on_exit=drain_on_exit,
        drain_grace_sec=drain_grace_sec,
        drain_until_clean_sec=drain_until_clean_sec,
        drain_max_runtime_sec=drain_max_runtime_sec,
        suppress_auto_guard=suppress_auto_guard,
        scope_to_current_tree=scope_to_current_tree,
        on_scan=on_scan,
        on_violation=on_violation,
    )


@dataclass(frozen=True, slots=True)
class HarnessExecutionContext:
    prefix: str
    repo_root: Path
    env: ProcessEnvironment
    limits: HarnessMemoryLimits
    artifact_root: Path

    @classmethod
    def from_env(
        cls,
        prefix: str,
        env: Mapping[str, str] | None = None,
        *,
        repo_root: Path | None = None,
        artifact_root: Path | None = None,
        limits: HarnessMemoryLimits | None = None,
    ) -> "HarnessExecutionContext":
        root = (repo_root or _REPO_ROOT).resolve()
        canonical_env = canonical_harness_env(env, repo_root=root)
        resolved_limits = limits or limits_from_env(prefix, canonical_env)
        resolved_artifact_root = artifact_root or harness_guard_artifact_dir(
            root, canonical_env
        )
        return cls(
            prefix=require_guard_stem(prefix),
            repo_root=root,
            env=canonical_env,
            limits=resolved_limits,
            artifact_root=resolved_artifact_root,
        )

    @property
    def memory_guard(self) -> dict[str, object]:
        return limits_summary(self.limits)

    def run(
        self,
        command: Sequence[str],
        *,
        cwd: str | Path | None = None,
        env: Mapping[str, str] | None = None,
        input: str | None = None,
        capture_output: bool = True,
        pipe_output: bool = False,
        stdout_capture_path: str | Path | None = None,
        stderr_capture_path: str | Path | None = None,
        capture_tail_bytes: int | None = None,
        text: bool = True,
        timeout: float | None = None,
        stream: str = "",
        progress_label: str | None = None,
        encoding: str = "utf-8",
        errors: str = "replace",
        on_spawn: Callable[[int], None] | None = None,
        cancellation_requested: Callable[[], bool] | None = None,
        closure_progress: Callable[[str], None] | None = None,
        running_summary_json: str | None = None,
        running_summary_environ: Mapping[str, str] | None = None,
        sampling_scope: str = "global",
        deadline_clock: Callable[[], float] | None = None,
    ) -> GuardedCompletedProcess:
        command_env = (
            self.env
            if env is None
            else canonical_harness_env(
                env,
                repo_root=self.repo_root,
            )
        )
        limits = (
            self.limits
            if env is None
            else limits_from_env(
                self.prefix,
                command_env,
            )
        )
        return guarded_completed_process(
            command,
            prefix=self.prefix,
            cwd=cwd,
            env=command_env,
            input=input,
            capture_output=capture_output,
            pipe_output=pipe_output,
            stdout_capture_path=stdout_capture_path,
            stderr_capture_path=stderr_capture_path,
            capture_tail_bytes=capture_tail_bytes,
            text=text,
            timeout=timeout,
            limits=limits,
            stream=stream,
            progress_label=progress_label,
            encoding=encoding,
            errors=errors,
            on_spawn=on_spawn,
            cancellation_requested=cancellation_requested,
            closure_progress=closure_progress,
            running_summary_json=running_summary_json,
            running_summary_environ=running_summary_environ,
            sampling_scope=sampling_scope,
            **memory_guard.deadline_clock_argument(deadline_clock),
        )

    def process_group_kwargs(self) -> ProcessGroupKwargs:
        return batch_process_group_kwargs(self.limits, env=self.env)

    def force_close_process_group(self, proc: subprocess.Popen[str]) -> None:
        force_close_process_group(proc)

    def start_repo_sentinel(
        self,
        *,
        label: str,
        drain_on_exit: bool = True,
        drain_grace_sec: float = 0.25,
        drain_until_clean_sec: float = 0.3,
        drain_max_runtime_sec: float = 5.0,
        suppress_auto_guard: bool = True,
        on_scan: Callable[
            [
                Sequence[process_sentinel.ProcessGroup],
                ResolvedMemoryLimits,
                float,
            ],
            None,
        ]
        | None = None,
        on_violation: Callable[
            [
                process_sentinel.SentinelViolation,
                ResolvedMemoryLimits,
                Mapping[str, object],
            ],
            None,
        ]
        | None = None,
    ) -> RepoProcessMemorySentinel | None:
        if _sentinel_active() or _external_repo_sentinel_active(self.prefix, self.env):
            return None
        sentinel = repo_process_sentinel(
            repo_root=self.repo_root,
            artifact_root=self.artifact_root,
            label=label,
            limits=self.limits,
            drain_on_exit=drain_on_exit,
            drain_grace_sec=drain_grace_sec,
            drain_until_clean_sec=drain_until_clean_sec,
            drain_max_runtime_sec=drain_max_runtime_sec,
            suppress_auto_guard=suppress_auto_guard,
            on_scan=on_scan,
            on_violation=on_violation,
        )
        sentinel.__enter__()
        return sentinel


@dataclass(frozen=True, slots=True)
class HarnessGuardScope:
    limits: HarnessMemoryLimits
    sentinel: RepoProcessMemorySentinel

    @property
    def memory_guard(self) -> dict[str, object]:
        return limits_summary(self.limits)


@contextlib.contextmanager
def guarded_harness_scope(
    *,
    prefix: str,
    repo_root: Path,
    artifact_root: Path,
    label: str,
    env: Mapping[str, str] | None = None,
    limits: HarnessMemoryLimits | None = None,
    drain_on_exit: bool = True,
    drain_grace_sec: float = 0.25,
    drain_until_clean_sec: float = 0.3,
    drain_max_runtime_sec: float = 5.0,
    on_scan: Callable[
        [
            Sequence[process_sentinel.ProcessGroup],
            ResolvedMemoryLimits,
            float,
        ],
        None,
    ]
    | None = None,
    on_violation: Callable[
        [
            process_sentinel.SentinelViolation,
            ResolvedMemoryLimits,
            Mapping[str, object],
        ],
        None,
    ]
    | None = None,
) -> Iterator[HarnessGuardScope]:
    resolved_limits = limits or limits_from_env(prefix, env)
    with repo_process_sentinel(
        repo_root=repo_root,
        artifact_root=artifact_root,
        label=label,
        limits=resolved_limits,
        drain_on_exit=drain_on_exit,
        drain_grace_sec=drain_grace_sec,
        drain_until_clean_sec=drain_until_clean_sec,
        drain_max_runtime_sec=drain_max_runtime_sec,
        on_scan=on_scan,
        on_violation=on_violation,
    ) as sentinel:
        yield HarnessGuardScope(limits=resolved_limits, sentinel=sentinel)

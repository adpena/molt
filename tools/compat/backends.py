"""Backend adapter registry for the multi-backend parity oracle (doc 66 FACT 2).

doc 66 §1.1 names the critical structural gap: tests/molt_diff.py is
SINGLE-BACKEND (native). It has `--build-profile` but no `--target`, so a
backend-specific divergence — where wasm/llvm produces a different answer
than native/CPython — is INVISIBLE. The pre-existing response was a *separate*
runner per backend (tools/wasm_diff.py), each hand-reimplementing the verdict
loop, which is the very dual-truth the project forbids.

This module is the structural fix's load-bearing half: a backend adapter is the
ONE thing that differs between backends — "given a .py file, produce
(stdout, stderr, returncode) for THIS backend". Everything downstream (the
CPython oracle, the `# MOLT_META` gating, the comparison law in
tools/compat/comparison.py, the cross-backend divergence sub-oracle) is
backend-independent and lives once in molt_diff.diff_test.

Adapters:
  * native — delegates to molt_diff's guarded build+run+RSS machinery (passed
    in as a callable to avoid an import cycle); this is the ONLY backend that
    keeps the daemon/RSS pipeline, because that pipeline is native-shaped.
  * wasm   — `molt build --target wasm` (linked) + the canonical node host shim
    `wasm/run_wasm.js`, with Node diagnostics separate from guest stderr.
  * llvm   — `molt build --target llvm` (emits a native binary) + run the binary
    under the shared memory guard. Available-gated on the LLVM toolchain.

Availability is detected once and a missing toolchain yields a LOUD `uncalibrated`
outcome (never a silent skip, never a false pass) — doc 66 FACT 1's `uncalibrated`
cell semantics.

Fault injection (test seam, not a workaround): when MOLT_COMPAT_FAULT_INJECT
names a backend (e.g. "wasm"), that backend's adapter perturbs its stdout
deterministically. This is how the cross-backend-divergence proof injects a
synthetic per-backend wrong answer to witness the oracle going RED, then reverts.
It lives at the adapter boundary precisely so it cannot leak into the comparison
law or the real backends' codegen.
"""

from __future__ import annotations

import json
from enum import StrEnum
import os
import math
import time
import re
import shutil
import signal
import subprocess
import hashlib
from collections.abc import Mapping, Sequence
from dataclasses import dataclass, field, replace
from pathlib import Path
from tools.memory_guard_core import harness_outcomes
from types import MappingProxyType
from typing import TYPE_CHECKING, Callable, Literal, NotRequired, Protocol, TypedDict

if TYPE_CHECKING:
    import ctypes

    from tools.compat.comparison import Outputs

    from tools.compat.admitted_clock import AdmittedClock
    from tools.compat.image_route import ImageObservation, Toolchain, ToolchainKey
    from tools.memory_guard_core.process_custody import GuardInfrastructureFailure

from molt.llvm_toolchain import (
    LlvmToolchainConfigError,
    verify_available_llvm_toolchain,
)
from molt.capability_policy import expand_capabilities, split_capability_tokens
from molt.compilation_target import TargetKind
from molt.file_locks import is_lock_wait_timeout
from molt.host_capacity import SHARED_JOBS_ENV, shared_jobs
from molt.cli.run_tier import (
    JIT_IMAGE_SUFFIX,
    jit_program_started,
    jit_runner_argv,
    jit_tier_refusal,
)
from molt.dx import scratch_dir
from molt.target_python import TargetPythonVersion, _parse_target_python_version
from molt.wasm_artifact import wasm_runtime_manifest_path
from tools.compat import diff_output_layout, test_policy

_REPO_ROOT = Path(__file__).resolve().parents[2]


# The canonical wasm host shim (also used by wasm_run_matrix.py).
# wasmtime/wasmer cannot satisfy the env.molt_*_host imports by design, so
# node is the supported runner for a Molt wasm module.
_RUN_WASM_JS = _REPO_ROOT / "wasm" / "run_wasm.js"


# ---------------------------------------------------------------------------
# Backend result + protocol
# ---------------------------------------------------------------------------


# Only complete allocator/exception diagnostics establish unmeasured exhaustion.
# Command lines, environment values, source excerpts and guard repro JSON are
# context, not allocation observations. In particular, neither SIGKILL nor an
# arbitrary occurrence of "oom" is an OOM verdict.
_ALLOCATION_FAILURE_LINE = re.compile(
    r"(?:MemoryError(?::[^\r\n]*)?"
    r"|(?:OOM|out of memory|cannot allocate memory|allocation failed)(?:: [^\r\n]*)?"
    r"|std::bad_alloc"
    r"|[ \t]*what\(\):[ \t]+std::bad_alloc"
    r"|terminate called after throwing an instance of ['\"]std::bad_alloc['\"]"
    r"|memory allocation (?:of )?[0-9]+ bytes failed"
    r"|LLVM ERROR: out of memory(?::[^\r\n]*)?"
    r"|FATAL ERROR: [^\r\n]*Allocation failed[^\r\n]*heap out of memory"
    r"|OSError: \[Errno 12\] Cannot allocate memory[^\r\n]*"
    r"|RuntimeError: (?:memory allocation failed|out of memory)(?::[^\r\n]*)?"
    r")",
    re.IGNORECASE,
)


class ReplayScope(StrEnum):
    FINAL = "final"
    PASSES = "passes"


@dataclass(frozen=True, slots=True)
class ReplayPolicy:
    """Every stage starts with a fresh allowance shared by all its calls."""

    scope: ReplayScope = ReplayScope.PASSES
    steps: int = 1_000_000

    def __post_init__(self) -> None:
        if type(self.steps) is not int or not 1 <= self.steps < 2**32:
            raise ValueError("TIR steps must be a positive 32-bit integer")


class TirOutcome(StrEnum):
    AGREED = "agreed"
    DIFFERENCE = "difference"
    REFUSED = "refused"
    LIMIT = "limit"
    REJECTED = "rejected"


class TirRoute(StrEnum):
    TIR_WRONG = "tir_wrong"
    BELOW_TIR = "tir_right_compiled_wrong"
    SHARED = "judge_and_compiled_agree_but_cpython_differs"
    UNRESOLVED = "unresolved"
    AGREED = "agreed"


class TirEffort(TypedDict):
    """What one replay cost, as the judge reports it. The judge owns the names
    of the phases (`ReplayPhase`)."""

    seconds: dict[str, float]
    functions: int
    steps: int
    # The phase that the deadline stopped. A complete replay has none.
    running: NotRequired[str]


class TirRow(TypedDict):
    routes: dict[str, TirRoute]
    fingerprints: dict[str, str]
    outcome: str
    checks: int
    unchecked: int
    agreed: bool
    first_difference: str | None
    observations: int
    opcodes: tuple[str, ...]
    error: str | None
    effort: dict[str, TirEffort]


@dataclass(frozen=True, slots=True)
class TirObservation:
    """A refusal cannot identify a wrong pass or establish agreement."""

    observations: int
    opcodes: tuple[str, ...]
    difference: str | None
    error: str | None

    limited: bool = False
    checks: int = 0
    unchecked: int = 0
    routes: tuple[tuple[str, TirRoute], ...] = ()
    fingerprints: tuple[tuple[str, str], ...] = ()
    # The compiler rejects the source, so no program exists to execute.
    rejected: bool = False
    effort: tuple[tuple[str, TirEffort], ...] = ()

    @property
    def outcome(self) -> TirOutcome:
        if self.difference is not None:
            return TirOutcome.DIFFERENCE
        if self.limited:
            return TirOutcome.LIMIT
        if self.rejected:
            return TirOutcome.REJECTED
        if self.error is not None or not self.observations:
            return TirOutcome.REFUSED
        return TirOutcome.AGREED

    def row(self) -> TirRow:
        return {
            "outcome": self.outcome.value,
            "routes": dict(self.routes),
            "fingerprints": dict(self.fingerprints),
            "checks": self.checks,
            "unchecked": self.unchecked,
            "agreed": self.outcome in (TirOutcome.AGREED, TirOutcome.REJECTED),
            "first_difference": self.difference,
            "observations": self.observations,
            "opcodes": self.opcodes,
            "error": self.error,
            "effort": dict(self.effort),
        }

    @classmethod
    def compare_targets(
        cls,
        targets: Sequence[str],
        results: Mapping[str, BackendResult],
        differing: Sequence[str],
    ) -> TirObservation:
        """Name the earliest observed difference independently on each route."""
        fingerprints: dict[str, str] = {}
        effort: dict[str, TirEffort] = {}
        routes: dict[str, TirRoute] = dict.fromkeys(targets, TirRoute.UNRESOLVED)
        stages: list[str] = []
        reasons: list[str] = []
        reached: set[str] = set()
        count = 0
        limited = False
        checks = unchecked = 0
        # CPython rejects this source with the same exception.
        if targets and all(
            name not in differing
            and (result := results.get(name)) is not None
            and result.tir is not None
            and result.tir.rejected
            for name in targets
        ):
            return cls.rejected_source()
        for name in targets:
            result = results.get(name)
            if result is None:
                reasons.append(f"{name}: missing backend result")
                continue
            if result.timed_out:
                limited = True
                phase = "compiler" if result.build_failed else "compiled program"
                reasons.append(f"{name}: {phase} deadline exceeded")
            elif result.tir is None:
                reasons.append(f"{name}: missing TIR execution")
            elif result.stdout is None or result.build_failed:
                reasons.append(f"{name}: missing compiled execution")
            if result.tir is None:
                continue
            trace = result.tir
            if (
                not result.build_failed
                and not result.timed_out
                and result.stdout is not None
            ):
                routes.update(trace.routes)
            fingerprints.update(trace.fingerprints)
            effort.update(trace.effort)
            limited |= trace.limited
            checks += trace.checks
            unchecked += trace.unchecked
            reached.update(trace.opcodes)
            count += trace.observations
            if trace.error is not None:
                reasons.append(f"{name}: {trace.error}")
            if trace.difference is not None:
                stages.append(f"{name}: {trace.difference}")
            elif (
                trace.error is None
                and trace.observations
                and name in differing
                and result.stdout is not None
                and not result.timed_out
                and not result.build_failed
            ):
                stages.append(f"backend {name}")
        return cls(
            count,
            tuple(sorted(reached)),
            ", ".join(stages) or None,
            "\n".join(reasons) or None,
            limited,
            checks,
            unchecked,
            tuple(routes.items()),
            tuple(fingerprints.items()),
            effort=tuple(effort.items()),
        )

    @classmethod
    def refused(cls, reason: str) -> TirObservation:
        return cls(0, (), None, reason)

    @classmethod
    def rejected_source(cls) -> TirObservation:
        return cls(0, (), None, None, rejected=True)


def _json_build_errors(stdout: str | None) -> list[str]:
    """The `errors` of a failed `molt build --json` envelope, else none."""
    try:
        payload = json.loads(stdout or "")
    except json.JSONDecodeError:
        return []
    if (
        not isinstance(payload, dict)
        or payload.get("command") != "build"
        or payload.get("status") != "error"
    ):
        return []
    errors = payload.get("errors")
    if not isinstance(errors, list):
        return []
    return [error for error in errors if isinstance(error, str)]


@dataclass(frozen=True)
class BackendResult:
    """One backend's outcome for a single test.

    `stdout` is None when the backend never produced output (build failed before
    execution). `build_failed` distinguishes a build failure from a run that
    produced empty stdout, so diff_test can mirror its existing "Molt failed to
    build" branch (the CPython-compile-error parity case).
    """

    stdout: str | None
    stderr: str
    returncode: int
    build_failed: bool = False
    detail: str = ""
    timed_out: bool = False
    child_returncode: int | None = None
    infrastructure_failure: GuardInfrastructureFailure | None = None
    rss_limit_exceeded: bool = False
    guard_signal: int | None = None
    child_stderr: str | None = None
    # The build identity a keyed result row carries (tools/keyed_results.py).
    build_identity: tuple[tuple[str, str], ...] | None = None

    tir: TirObservation | None = None
    image: ImageObservation | None = None

    def __post_init__(self) -> None:
        # Preserve the child stream before adapters append build stdout,
        # deadline prose, cleanup messages or reproduction instructions.
        if self.child_stderr is None:
            object.__setattr__(self, "child_stderr", self.stderr)

    @property
    def resource_failure(
        self,
    ) -> Literal["rss_limit_exceeded", "allocation_failed"] | None:
        if self.infrastructure_failure is not None:
            return None
        if self.rss_limit_exceeded:
            return "rss_limit_exceeded"
        if (
            self.timed_out
            or self.guard_signal is not None
            or self.returncode in (0, 124)
        ):
            return None
        lines = (self.child_stderr or "").splitlines()
        # An ownership/header abort must remain visible even if cleanup also
        # reports an allocation exception. Measured RSS remains authoritative.
        if any(line.startswith("molt fatal:") for line in lines):
            return None
        # A guarded compiler nested inside a CLI/batch server reports its RSS
        # observation in the child stream. Accept that canonical diagnostic,
        # never the guard's reproduction/environment/ancestry payload.
        if any(line.startswith("memory_guard: RSS limit exceeded; ") for line in lines):
            return "rss_limit_exceeded"
        if any(_ALLOCATION_FAILURE_LINE.fullmatch(line) for line in lines):
            return "allocation_failed"
        return None

    @classmethod
    def from_process(
        cls,
        proc: subprocess.CompletedProcess[str]
        | subprocess.CompletedProcess[bytes]
        | BackendResult,
    ) -> BackendResult:
        if isinstance(proc, cls):
            return proc
        return cls(
            None if proc.stdout is None else cls._text(proc.stdout),
            cls._text(proc.stderr),
            proc.returncode,
            timed_out=bool(getattr(proc, "timed_out", False)),
            child_returncode=getattr(proc, "child_returncode", None),
            infrastructure_failure=getattr(proc, "infrastructure_failure", None),
            rss_limit_exceeded=getattr(proc, "violation", None) is not None,
            guard_signal=getattr(proc, "guard_signal", None),
            child_stderr=cls._text(getattr(proc, "child_stderr", proc.stderr)),
        )

    @staticmethod
    def _text(value: str | bytes | None) -> str:
        return (
            value.decode("utf-8", errors="surrogateescape")
            if isinstance(value, bytes)
            else value or ""
        )

    @classmethod
    def from_deadline(
        cls,
        *,
        timeout: float | int,
        stdout: str | bytes | None = None,
        stderr: str | bytes | None = None,
        build_failed: bool = False,
    ) -> BackendResult:
        out_text = cls._text(stdout)
        err_text = cls._text(stderr)
        child_stderr = err_text
        deadline = f"timeout after {timeout}s"
        err_text = "\n".join(part for part in (err_text, deadline) if part)
        return cls(
            stdout=None if build_failed else out_text,
            stderr=(
                "\n".join(part for part in (out_text, err_text) if part)
                if build_failed
                else err_text
            ),
            returncode=124,
            build_failed=build_failed,
            timed_out=True,
            child_stderr=child_stderr,
        )

    def as_build_failure(
        self, *, detail: str, fallback: str, json_output: bool = False
    ) -> BackendResult:
        # Preserve the compiler's exception before consuming the build envelope.
        # Guest stdout and guard diagnostics never supply compiler errors.
        child_stderr = self.child_stderr
        if json_output and self.returncode and self.stdout:
            errors = _json_build_errors(self.stdout)
            if errors:
                child_stderr = "\n".join(
                    part for part in (child_stderr, *errors) if part
                )
        diagnostics = "\n".join(
            part for part in (self.stdout or "", self.stderr) if part
        )
        infrastructure_failure = self.infrastructure_failure
        if (
            infrastructure_failure is None
            and not self.timed_out
            and is_lock_wait_timeout(child_stderr or "")
        ):
            from tools.memory_guard_core.process_custody import (
                GuardInfrastructureFailure,
            )

            # Another build held a lock past the wait's bound. The compiler
            # gave no answer about this program (HF-388).
            infrastructure_failure = GuardInfrastructureFailure(
                "build_lock_wait", ("the build lock wait expired",)
            )
        return replace(
            self,
            infrastructure_failure=infrastructure_failure,
            stdout=None,
            child_stderr=child_stderr,
            stderr=diagnostics or fallback,
            returncode=self.returncode if self.returncode != 0 else 1,
            build_failed=True,
            detail=detail,
        )


@dataclass(frozen=True)
class BackendAvailability:
    available: bool
    reason: str = ""


def stdlib_profile_from_environment(
    environment: Mapping[str, str],
) -> Literal["micro", "full"] | None:
    """Resolve the differential selector once for every execution transport."""
    raw = environment.get("MOLT_DIFF_STDLIB_PROFILE", "").strip().lower()
    if not raw:
        return None
    if raw == "micro":
        return "micro"
    if raw == "full":
        return "full"
    raise ValueError("MOLT_DIFF_STDLIB_PROFILE must be 'micro' or 'full'")


@dataclass(frozen=True, slots=True)
class TimeoutPolicy:
    """Resolved phase caps shared by reservation and every execution transport."""

    cpython: float | None
    backends: tuple[tuple[str, float | None, float | None], ...]

    @classmethod
    def from_environment(cls, env: Mapping[str, str]) -> "TimeoutPolicy":
        from tools import harness_memory_guard

        def positive(name: str) -> float | None:
            try:
                value = float(env.get(name, ""))
            except ValueError:
                return None
            return value if math.isfinite(value) and value > 0 else None

        run = positive("MOLT_DIFF_TIMEOUT")
        build = positive("MOLT_DIFF_BUILD_TIMEOUT")
        if build is None:
            # Use the same build allowance as scheduled differential comparisons
            # without imposing a new deadline on local guest or oracle runs.
            seed = run
            if seed is None:
                from tools.nightly_sharding import SHARD_ITEM_TIMEOUTS_S

                seed = SHARD_ITEM_TIMEOUTS_S["differential"]
                if seed is None or seed <= 0:
                    raise ValueError(
                        "differential builds require a positive item timeout"
                    )
            build = max(seed * 2.0, 300.0)
            if not math.isfinite(build):
                raise ValueError("MOLT_DIFF_TIMEOUT overflows the native build timeout")
        phases = [("native", build, run)]
        # The JIT run budget includes local machine-code emission and relocation.
        for backend, default_build, default_run in (
            ("wasm", 600.0, 60.0),
            ("llvm", 900.0, 60.0),
            ("jit", 600.0, 600.0),
        ):
            values = []
            for phase, default in (("BUILD", default_build), ("RUN", default_run)):
                value = harness_memory_guard.timeout_from_env(
                    f"MOLT_COMPAT_{backend.upper()}_{phase}", env, default=default
                )
                values.append(value if value is None or math.isfinite(value) else None)
            phases.append((backend, *values))
        return cls(run, tuple(phases))

    def phase(
        self, backend: str, phase: Literal["build", "run", "first_run"]
    ) -> float | None:
        for name, build, run in self.backends:
            if name == backend:
                if phase == "build":
                    return build
                if phase == "first_run" and build is not None and run is not None:
                    # A fresh native image has not established execution
                    # readiness. Spend the attempt's unused build allowance,
                    # never a new reservation or another backend's time.
                    cold = build + run
                    return cold if math.isfinite(cold) else run
                return run
        raise ValueError(f"unknown differential backend {backend!r}")

    def reservation(
        self, targets: Sequence[str], *, cpython: bool = True, build_only: bool = False
    ) -> float | None:
        caps = [self.cpython] if cpython else []
        for backend in targets:
            caps.append(self.phase(backend, "build"))
            if not build_only:
                caps.append(self.phase(backend, "run"))
        if any(cap is None for cap in caps):
            return None
        total = sum(cap for cap in caps if cap is not None)
        return total if math.isfinite(total) else None


class ItemBudgetExpired(RuntimeError):
    """No child was dispatched; preserved as a typed harness timeout."""

    def __init__(self, *, build_failed: bool = False):
        self.build_failed = build_failed
        super().__init__("differential item budget exhausted before dispatch")

    def result(self) -> BackendResult:
        return BackendResult.from_deadline(
            timeout=0, stderr=str(self), build_failed=self.build_failed
        )


@dataclass(frozen=True, slots=True)
class ItemBudget:
    """One dispatch-pinned monotonic deadline, including queued/startup time.

    It is plain typed worker data, never an environment variable. Startup ping,
    the selected build and guest execution spend the same remaining time.
    The worker that runs the item reads the deadline on its admitted clock,
    which leaves out CPU starvation; a suite deadline stays on wall time.
    """

    policy: TimeoutPolicy
    deadline: float | None
    suite_bound: bool = False
    clock: AdmittedClock | None = None

    @classmethod
    def start(
        cls,
        policy: TimeoutPolicy,
        targets: Sequence[str],
        *,
        cpython: bool = True,
        build_only: bool = False,
        suite_deadline: float | None = None,
    ) -> "ItemBudget":
        duration = policy.reservation(targets, cpython=cpython, build_only=build_only)
        deadline = None if duration is None else time.monotonic() + duration
        if suite_deadline is not None:
            deadline = (
                suite_deadline if deadline is None else min(deadline, suite_deadline)
            )
        return cls(policy, deadline, suite_bound=suite_deadline is not None)

    def on_admitted_time(self) -> "ItemBudget":
        """This deadline on the calling process tree's admitted clock."""
        from tools.compat.admitted_clock import AdmittedClock, starvation_reported

        if self.deadline is None or self.suite_bound or not starvation_reported():
            return self
        return replace(self, clock=AdmittedClock(wall=time.monotonic))

    def _now(self) -> float:
        return time.monotonic() if self.clock is None else self.clock()

    def for_backend(self, backend: str, *, build_only: bool = False) -> "ItemBudget":
        """Narrow once to this attempt's existing build/run reservation.

        Clamp before availability and compilation. Re-entering a direct adapter
        can narrow this deadline but cannot restart or extend it.
        """
        duration = self.policy.reservation(
            (backend,), cpython=False, build_only=build_only
        )
        if duration is None:
            return self
        deadline = self._now() + duration
        if self.deadline is not None and self.deadline <= deadline:
            return self
        return replace(self, deadline=deadline)

    def limit(self, cap: float | None) -> float | None:
        if self.deadline is None:
            return cap
        remaining = max(0.0, self.deadline - self._now())
        return remaining if cap is None else min(cap, remaining)

    def expired(self) -> bool:
        return self.deadline is not None and self._now() >= self.deadline

    def probe_timeout(self, cap: float) -> float:
        value = self.limit(cap)
        if value == 0:
            raise ItemBudgetExpired(build_failed=True)
        assert value is not None
        return value

    def check(self, *, build_failed: bool = False) -> None:
        if self.expired():
            raise ItemBudgetExpired(build_failed=build_failed)

    def exhausted_result(self, *, build_failed: bool = False) -> BackendResult:
        return BackendResult.from_deadline(
            timeout=0,
            stderr="differential item budget exhausted before dispatch",
            build_failed=build_failed,
        )


@dataclass(frozen=True, slots=True)
class CompilerFrontend:
    """The CPython that runs the Molt compiler for one differential run.

    ``environment_root`` is the managed image that owns ``python``; ``None``
    means the harness interpreter itself serves (HF-726).
    """

    python: str
    version: str
    environment_root: Path | None = None

    def __post_init__(self) -> None:
        if not isinstance(self.python, str) or not self.python:
            raise TypeError("compiler frontend must name one executable")
        if (
            self.environment_root is not None
            and not self.environment_root.is_absolute()
        ):
            raise ValueError("compiler frontend image root must be absolute")


@dataclass(frozen=True, slots=True)
class ImageCorpus:
    """Programs that the Rust image route builds, one toolchain for each key."""

    toolchains: Mapping[ToolchainKey, Toolchain]


@dataclass(frozen=True, slots=True)
class TirCorpus(ImageCorpus):
    """An image corpus whose TIR a judge runs."""

    exchange: Callable[[bytes, float | None], dict[str, object]]
    policy: ReplayPolicy = ReplayPolicy()


@dataclass(frozen=True, slots=True)
class ProgramInputs:
    """What one program needs beside its source. Both sides get the same."""

    args: tuple[str, ...] = ()
    import_roots: tuple[str, ...] = ()

    def python_path(self, declared: str) -> str:
        return os.pathsep.join((declared, *self.import_roots))


@dataclass(frozen=True, slots=True)
class BackendExecutionContext:
    """One immutable compiler/runtime policy shared by every backend."""

    target_python: TargetPythonVersion
    molt_cli_python: str
    build_profile: str
    capabilities: str
    environment: Mapping[str, str]
    budget: ItemBudget
    # Only declared guest changes travel across the local replay channel.
    declared_environment: tuple[str, ...] = field(default=(), kw_only=True)
    include_modules: tuple[str, ...] = field(default=(), kw_only=True)
    args: tuple[str, ...] = field(default=(), kw_only=True)
    compiler_environment_root: Path | None = None
    reference: tuple[ImageCorpus, Outputs] | None = None
    batch_build: (
        Callable[
            [str, str, Path, Path | None, BackendExecutionContext, dict[str, str]],
            BackendResult,
        ]
        | None
    ) = None
    stdlib_profile: Literal["micro", "full"] | None = field(init=False)

    def extend_build_args(self, cmd: list[str]) -> None:
        """Apply the declared module closure to every command-line backend."""
        if self.stdlib_profile is not None:
            cmd.extend(["--stdlib-profile", self.stdlib_profile])
        for module in self.include_modules:
            cmd.extend(["--include-module", module])

    def runtime_grants(self) -> str:
        """Supply the same expanded grants to the runtime and its test image."""
        grants, _profiles = expand_capabilities(
            split_capability_tokens(self.capabilities)
        )
        return ",".join(grants)

    def __post_init__(self) -> None:
        if not isinstance(self.target_python, TargetPythonVersion):
            raise TypeError("backend target Python must use TargetPythonVersion")
        canonical_target = _parse_target_python_version(self.target_python.short)
        if self.target_python != canonical_target:
            raise ValueError("backend target Python must be canonical")
        if not isinstance(self.molt_cli_python, str) or not self.molt_cli_python:
            raise TypeError("backend CLI Python must name one executable")
        if self.compiler_environment_root is not None and (
            not isinstance(self.compiler_environment_root, Path)
            or not self.compiler_environment_root.is_absolute()
        ):
            raise TypeError("backend compiler image root must be an absolute path")
        if any(
            not isinstance(key, str) or not isinstance(value, str)
            for key, value in self.environment.items()
        ):
            raise TypeError("backend execution environment must be string-to-string")
        object.__setattr__(
            self, "stdlib_profile", stdlib_profile_from_environment(self.environment)
        )
        object.__setattr__(
            self,
            "environment",
            MappingProxyType(dict(sorted(self.environment.items()))),
        )

    def for_backend(self, name: str) -> BackendExecutionContext:
        """This context under ``name``'s narrowed budget.

        When nothing narrows, the context itself: an adapter passes its
        caller's context through without rebuilding (and re-validating) it.
        """
        budget = self.budget.for_backend(name)
        return self if budget is self.budget else replace(self, budget=budget)


class BackendAdapter(Protocol):
    """A backend knows how to (a) report availability and (b) build+run a file."""

    name: str

    def availability(self, budget: ItemBudget | None = None) -> BackendAvailability: ...

    def build_and_run(
        self,
        file_path: str,
        *,
        context: BackendExecutionContext,
    ) -> BackendResult: ...


# ---------------------------------------------------------------------------
# Fault injection (test seam for the cross-backend-divergence proof)
# ---------------------------------------------------------------------------


def _fault_injection_targets() -> set[str]:
    raw = os.environ.get("MOLT_COMPAT_FAULT_INJECT", "").strip()
    if not raw:
        return set()
    return {tok.strip().lower() for tok in raw.split(",") if tok.strip()}


def _apply_fault_injection(backend: str, result: BackendResult) -> BackendResult:
    """Deterministically perturb a backend's stdout when fault-injected.

    Applied at exactly ONE layer — the harness's per-backend boundary
    (molt_diff._run_backend_for_diff) — uniformly for every backend, so adapters
    stay pure build+run. Used ONLY by the divergence-catch proof to inject a
    synthetic per-backend wrong answer: it appends a stable marker line so the
    perturbed backend diverges from CPython AND from the other backends,
    exercising both the per-backend-vs-CPython and cross-backend checks. Inert
    unless MOLT_COMPAT_FAULT_INJECT names this backend.
    """
    if (
        result.infrastructure_failure is not None
        or backend.lower() not in _fault_injection_targets()
    ):
        return result
    if result.stdout is None:
        # Even a build failure becomes a visible, distinct divergence so the
        # proof can witness the RED regardless of where the fault lands.
        return replace(
            result,
            stdout=f"<MOLT_COMPAT_FAULT_INJECT::{backend}>\n",
            build_failed=False,
            detail="fault-injected stdout (was build failure)",
        )
    perturbed = result.stdout + f"<MOLT_COMPAT_FAULT_INJECT::{backend}>\n"
    return replace(
        result,
        stdout=perturbed,
        detail="fault-injected stdout",
    )


# ---------------------------------------------------------------------------
# Native adapter — delegates to molt_diff's rich build+run machinery
# ---------------------------------------------------------------------------

# The native build+run path is deeply tied to molt_diff's daemon custody, RSS
# measurement and build-lock pruning. Rather than fork that
# machinery, the native adapter is constructed with a callable that runs it
# (molt_diff.run_molt), keeping the single rich implementation as the source of
# truth and this module free of an import cycle.
RunMoltCallable = Callable[..., BackendResult]


@dataclass
class NativeAdapter:
    """Native backend: the existing molt_diff build+run path, unchanged."""

    run_molt: RunMoltCallable
    name: str = "native"

    def availability(self, budget: ItemBudget | None = None) -> BackendAvailability:
        # Native is always available in the differential harness — it is the
        # backend molt_diff has always driven.
        return BackendAvailability(available=True)

    def build_and_run(
        self,
        file_path: str,
        *,
        context: BackendExecutionContext,
    ) -> BackendResult:
        return self.run_molt(
            file_path,
            context.build_profile,
            execution_context=context,
        )


# ---------------------------------------------------------------------------
# Shared cross-backend build/run helpers
# ---------------------------------------------------------------------------


def suite_trip_outcome(
    evidence: harness_outcomes.SuiteTripEvidence | None,
) -> BackendResult | None:
    """Suite-level admission/summary outcome, with no claimed child execution."""
    if evidence is None:
        return None
    return BackendResult(
        "",
        evidence.message + "\n",
        harness_outcomes.memory_guard.INFRASTRUCTURE_RETURN_CODE
        if evidence.infrastructure_failure is not None
        else harness_outcomes.memory_guard.GUARD_RETURN_CODE,
        infrastructure_failure=evidence.infrastructure_failure,
        rss_limit_exceeded=bool(evidence.trips),
        child_stderr="",
    )


def merge_suite_trip_result(
    result: BackendResult,
    process: object,
    evidence: harness_outcomes.SuiteTripEvidence | None,
) -> BackendResult:
    """Attribute a suite kill only to the captured launch instance it targeted.

    A malformed marker belongs to the parent suite outcome, not an unrelated
    child's diagnostics. A child that completed normally retains that success.
    Existing child deadline/signal/infrastructure observations keep precedence.
    """
    if result.timed_out or result.guard_signal is not None:
        return result
    child_returncode = getattr(process, "child_returncode", None)
    if child_returncode is None:
        child_returncode = getattr(process, "returncode", None)
    if child_returncode in {None, 0}:
        return result
    child = getattr(process, "child_process", None)
    owned = getattr(process, "owned_process_identities", ())
    local = getattr(process, "suite_trip_evidence", None)
    matched = harness_outcomes.matching_suite_trips(
        child,
        owned,
        request_started_at_ns=getattr(process, "request_started_at_ns", None),
        evidence=(local, evidence),
        request_finished_at_ns=getattr(process, "request_finished_at_ns", None),
    )
    if not matched:
        if (
            isinstance(local, harness_outcomes.SuiteTripEvidence)
            and local.infrastructure_failure is not None
            and result.infrastructure_failure is None
        ):
            return replace(
                result,
                returncode=harness_outcomes.memory_guard.INFRASTRUCTURE_RETURN_CODE,
                stderr=result.stderr + "\n" + local.message,
                infrastructure_failure=local.infrastructure_failure,
            )
        return result
    message = "\n".join(dict.fromkeys(trip.details for trip, _ in matched)) + "\n"
    return replace(
        result,
        returncode=result.returncode
        if result.infrastructure_failure is not None
        else harness_outcomes.memory_guard.GUARD_RETURN_CODE,
        stderr=result.stderr if message in result.stderr else result.stderr + message,
        rss_limit_exceeded=True,
    )


# The operator's stop of a running suite: one shared integer, 0 while the
# suite runs, else the signal that stopped it. The suite creates it, binds it in
# its own process and hands it to every worker through the pool initializer, so
# a guarded command that is running when the operator stops the suite ends at
# once, with that signal as its outcome, instead of finishing its item budget
# (HF-232). A shared integer needs no lock, so a signal handler may write it.
_suite_stop: ctypes.c_int | None = None


def bind_suite_stop(stop: ctypes.c_int | None) -> None:
    """Bind this process's suite stop; ``None`` unbinds it."""
    global _suite_stop
    _suite_stop = stop


# The jobs of the running suite, from its one admission. The pool initializer
# hands the count to every worker, and each compiler gets its part.
_suite_jobs = 1


def bind_suite_jobs(jobs: int) -> None:
    """Bind the jobs that share this process's capacity."""
    global _suite_jobs
    _suite_jobs = jobs


def suite_stop_signal() -> int | None:
    """The signal that stopped the suite, or ``None`` while it runs."""
    stop = _suite_stop
    if stop is None or stop.value == 0:
        return None
    return stop.value


def suite_stop_requested() -> bool:
    return suite_stop_signal() is not None


def suite_stop_outcome(signum: int) -> BackendResult:
    """A command the stopped suite does not start."""
    return BackendResult(
        None,
        f"Operator stopped the suite with {signal.Signals(signum).name}; "
        "the command was not started.\n",
        128 + signum,
        guard_signal=signum,
        child_stderr="",
    )


def with_suite_stop(result: BackendResult, process: object) -> BackendResult:
    """Report a command that the suite stop cancelled as stopped by its signal."""
    if result.guard_signal is not None or not getattr(process, "cancelled", False):
        return result
    signum = suite_stop_signal()
    if signum is None:
        return result
    return replace(result, guard_signal=signum)


def _guarded_run(
    cmd: list[str],
    *,
    prefix: str,
    env: dict[str, str],
    budget: ItemBudget,
    backend: str,
    phase: Literal["build", "run", "first_run"],
    cwd: str | None = None,
    stdin: bytes | None = None,
) -> BackendResult:
    """Run every cross-backend build/artifact under the shared typed guard."""
    from tools import harness_memory_guard

    trip = suite_trip_outcome(harness_outcomes.read_suite_trip(env))
    if trip is not None:
        return trip
    stopped_by = suite_stop_signal()
    if stopped_by is not None:
        return suite_stop_outcome(stopped_by)
    timeout = budget.limit(budget.policy.phase(backend, phase))
    if timeout == 0:
        return budget.exhausted_result(build_failed=phase == "build")
    proc = harness_memory_guard.guarded_completed_process(
        cmd,
        prefix=prefix,
        cwd=cwd,
        env=env,
        input=stdin,
        capture_output=True,
        pipe_output=os.name == "posix",
        text=False,
        timeout=timeout,
        deadline_clock=budget.clock,
        cancellation_requested=suite_stop_requested,
    )
    return merge_suite_trip_result(
        with_suite_stop(BackendResult.from_process(proc), proc),
        proc,
        harness_outcomes.read_suite_trip(env),
    )


def guest_environment(environment: Mapping[str, str]) -> dict[str, str]:
    """Use the same hash seed for oracle, compiled guests and the TIR stream."""
    return {**environment, "PYTHONHASHSEED": "0"}


def compiler_environment(
    context: BackendExecutionContext, env: Mapping[str, str]
) -> dict[str, str]:
    """``env`` for a compiler child: inside the frontend's image, if it has one.

    It also names the jobs that share the host, so that the compiler sizes its
    workers to its part: this suite's jobs, times the jobs that share the host
    with the suite. Only compiler launches take the projection. Guest runs keep ``env``: the
    runtime reads ``PYTHONDONTWRITEBYTECODE`` into ``sys.flags``, and the
    CPython oracle never sees the image either.
    """
    env = dict(env)
    if _suite_jobs > 1:
        env[SHARED_JOBS_ENV] = str(shared_jobs() * _suite_jobs)
    root = context.compiler_environment_root
    if root is None:
        return env
    from molt.dx import DxProject

    return dict(DxProject(_REPO_ROOT).projected_uv_run_env(env, root=root))


def _cross_build_env(context: BackendExecutionContext) -> dict[str, str]:
    env = guest_environment(context.environment)
    selected = diff_output_layout.enforce_child(env, repo_root=_REPO_ROOT)
    if selected is not None:
        for name in ("TMPDIR", "TEMP", "TMP"):
            env[name] = str(selected / "guest-tmp")
    # CLI profiles are development input; runtimes consume only atomic grants.
    # An explicit empty selection must also replace inherited permissions.
    env["MOLT_CAPABILITIES"] = context.runtime_grants()
    return env


def _build_cmd(
    file_path: str,
    target: str,
    out_dir: Path,
    context: BackendExecutionContext,
    *,
    extra_build_args: list[str] | None = None,
) -> list[str]:
    cmd = [
        context.molt_cli_python,
        "-m",
        "molt.cli",
        "build",
        file_path,
        "--target",
        target,
        "--build-profile",
        context.build_profile,
        "--python-version",
        context.target_python.short,
        "--respect-pythonpath",
        "--out-dir",
        str(out_dir),
    ]
    if context.capabilities:
        cmd.extend(["--capabilities", context.capabilities])
    context.extend_build_args(cmd)
    if extra_build_args:
        cmd.extend(extra_build_args)
    return cmd


def _with_adapter_scratch(
    backend: str,
    file_path: str,
    run: Callable[[Path], BackendResult],
    *,
    environment: Mapping[str, str],
) -> BackendResult:
    if backend not in {"wasm", "llvm", "jit", "image"}:
        raise ValueError("unknown adapter scratch namespace")
    npath = test_policy.normalize_repo_relative(file_path)
    environment = dict(environment)
    run_id = environment.get("MOLT_DIFF_RUN_ID", "").strip() or "adhoc"
    run_key = hashlib.sha256(run_id.encode()).hexdigest()[:16]
    file_key = hashlib.sha256(npath.encode()).hexdigest()[:16]
    root = _cross_scratch_root(environment)
    lease = diff_output_layout.new_guest_leaf(
        root / backend,
        prefix=f"{run_key}-{file_key}-",
        boundary=root,
        environment=environment,
        repo_root=_REPO_ROOT,
    )
    return run_with_guest_outputs(
        [lease], lambda: run(lease.path), environment=environment, repo_root=_REPO_ROOT
    )


def run_with_guest_outputs(
    leases: Sequence[diff_output_layout.GuestOutputLease],
    run: Callable[[], BackendResult],
    *,
    environment: Mapping[str, str],
    repo_root: Path,
    keep: bool | None = None,
) -> BackendResult:
    """Retire owned leases in reverse order without replacing guest evidence.

    A runner may append a newly acquired lease to the supplied list during
    setup. Both setup failures and returned outcomes drain that same list.
    """
    if keep is None:
        keep = diff_output_layout.keep_artifacts(environment)

    def retire() -> tuple[str, ...]:
        diagnostics = []
        for lease in reversed(leases):
            diagnostic = lease.retire(
                environment=environment, repo_root=repo_root, keep=keep
            )
            if diagnostic:
                diagnostics.append(diagnostic)
        return tuple(diagnostics)

    try:
        result = run()
    except ItemBudgetExpired as error:
        result = error.result()
    except BaseException as error:
        for diagnostic in retire():
            error.add_note(diagnostic)
        raise
    diagnostics = retire()
    if not diagnostics:
        return result
    from tools.memory_guard_core.process_custody import GuardInfrastructureFailure

    existing = result.infrastructure_failure
    return replace(
        result,
        infrastructure_failure=GuardInfrastructureFailure(
            phase=existing.phase
            if existing is not None
            else "temporary_artifact_custody",
            details=(*existing.details, *diagnostics)
            if existing is not None
            else diagnostics,
        ),
        detail="\n".join(part for part in (result.detail, *diagnostics) if part),
    )


def _cross_scratch_root(environment: Mapping[str, str]) -> Path:
    selected = diff_output_layout.selected_for_compat(environment, repo_root=_REPO_ROOT)
    if selected is not None:
        root = selected / "compat-scratch"
        root.mkdir(parents=True, exist_ok=True)
        return root
    raw = environment.get("MOLT_COMPAT_SCRATCH_ROOT", "").strip()
    if raw:
        root = Path(raw).expanduser()
    else:
        root = scratch_dir(_REPO_ROOT, "compat_backends", environment)
    root.mkdir(parents=True, exist_ok=True)
    return root


# ---------------------------------------------------------------------------
# WASM adapter
# ---------------------------------------------------------------------------


@dataclass
class WasmAdapter:
    name: str = "wasm"

    def availability(self, budget: ItemBudget | None = None) -> BackendAvailability:
        if shutil.which("node") is None:
            return BackendAvailability(
                available=False,
                reason="node not on PATH (canonical wasm host shim "
                "wasm/run_wasm.js requires node)",
            )
        if not _RUN_WASM_JS.exists():
            return BackendAvailability(
                available=False, reason=f"missing wasm host shim {_RUN_WASM_JS}"
            )
        return BackendAvailability(available=True)

    def build_and_run(
        self,
        file_path: str,
        *,
        context: BackendExecutionContext,
    ) -> BackendResult:
        if context.budget.expired():
            return context.budget.exhausted_result(build_failed=True)
        return _with_adapter_scratch(
            self.name,
            file_path,
            lambda out_dir: self._build_and_run_owned(
                file_path, context=context, out_dir=out_dir
            ),
            environment=context.environment,
        )

    def _build_and_run_owned(
        self, file_path: str, *, context: BackendExecutionContext, out_dir: Path
    ) -> BackendResult:
        env = _cross_build_env(context)
        # Build a linked module so the canonical node shim can run it directly.
        env.setdefault("MOLT_WASM_LINKED", "1")
        if context.batch_build is not None:
            build = context.batch_build(
                self.name,
                file_path,
                out_dir,
                None,
                context,
                compiler_environment(context, env),
            )
        else:
            cmd = _build_cmd(
                file_path,
                "wasm",
                out_dir,
                context,
                extra_build_args=["--linked", "--require-linked"],
            )
            build = _guarded_run(
                cmd,
                prefix="MOLT_COMPAT_WASM_BUILD",
                env=compiler_environment(context, env),
                budget=context.budget,
                backend=self.name,
                phase="build",
                cwd=str(_REPO_ROOT),
            )
        linked = out_dir / "output_linked.wasm"
        if not linked.exists():
            linked = out_dir / "output.wasm"
        if build.returncode != 0 or not linked.exists():
            failure = build.as_build_failure(
                detail="wasm build produced no linked module",
                fallback="wasm build failed",
            )
            return failure
        run_env = dict(env)
        manifest = wasm_runtime_manifest_path(linked)
        warnings_path = out_dir / "node-warnings.log"
        warnings_path.touch(exist_ok=False)
        result = _guarded_run(
            [
                shutil.which("node") or "node",
                f"--redirect-warnings={warnings_path}",
                str(_RUN_WASM_JS),
                str(manifest),
            ],
            prefix="MOLT_COMPAT_WASM_RUN",
            env=run_env,
            budget=context.budget,
            backend=self.name,
            phase="run",
            # WASI preopens dot. Guest-relative writes and tempfile's valid
            # cwd fallback belong to this existing per-case output lease.
            cwd=str(out_dir),
        )
        try:
            host_warnings = warnings_path.read_bytes().decode(
                "utf-8", errors="surrogateescape"
            )
        except OSError as error:
            from tools.memory_guard_core.process_custody import (
                GuardInfrastructureFailure,
            )

            diagnostic = f"cannot read Node host warnings {warnings_path}: {error}"
            existing = result.infrastructure_failure
            return replace(
                result,
                infrastructure_failure=GuardInfrastructureFailure(
                    phase=existing.phase
                    if existing is not None
                    else "temporary_artifact_custody",
                    details=(*existing.details, diagnostic)
                    if existing is not None
                    else (diagnostic,),
                ),
                detail="\n".join(part for part in (result.detail, diagnostic) if part),
            )
        # Preserve every guest byte and Node failure; process warnings remain
        # inspectable diagnostics without becoming the program's stderr oracle.
        if host_warnings:
            return replace(result, stderr=result.stderr + host_warnings)
        return result


# ---------------------------------------------------------------------------
# LLVM adapter
# ---------------------------------------------------------------------------


@dataclass
class LlvmAdapter:
    name: str = "llvm"

    def availability(self, budget: ItemBudget | None = None) -> BackendAvailability:
        try:
            verification = verify_available_llvm_toolchain(
                _REPO_ROOT,
                probe_timeout=None if budget is None else budget.probe_timeout,
            )
        except LlvmToolchainConfigError as exc:
            if budget is not None:
                budget.check(build_failed=True)
            return BackendAvailability(available=False, reason=str(exc))
        if verification is not None:
            return BackendAvailability(available=True)
        return BackendAvailability(
            available=False,
            reason="complete manifest-compatible LLVM/MLIR/LLD/Polly SDK not found",
        )

    def build_and_run(
        self,
        file_path: str,
        *,
        context: BackendExecutionContext,
    ) -> BackendResult:
        context = context.for_backend(self.name)
        if context.budget.expired():
            return context.budget.exhausted_result(build_failed=True)
        return _with_adapter_scratch(
            self.name,
            file_path,
            lambda out_dir: self._build_and_run_owned(
                file_path, context=context, out_dir=out_dir
            ),
            environment=context.environment,
        )

    def _build_and_run_owned(
        self, file_path: str, *, context: BackendExecutionContext, out_dir: Path
    ) -> BackendResult:
        env = _cross_build_env(context)

        stem = Path(file_path).stem
        output_binary = out_dir / f"{stem}_molt"
        if context.batch_build is not None:
            build = context.batch_build(
                self.name,
                file_path,
                out_dir,
                output_binary,
                context,
                compiler_environment(context, env),
            )
        else:
            cmd = _build_cmd(
                file_path,
                "llvm",
                out_dir,
                context,
                extra_build_args=["--emit", "bin", "--output", str(output_binary)],
            )
            build = _guarded_run(
                cmd,
                prefix="MOLT_COMPAT_LLVM_BUILD",
                env=compiler_environment(context, env),
                budget=context.budget,
                backend=self.name,
                phase="build",
                cwd=str(_REPO_ROOT),
            )
        binary = output_binary
        if not binary.exists() and (out_dir / f"{stem}_molt.exe").exists():
            binary = out_dir / f"{stem}_molt.exe"
        if build.returncode != 0 or not binary.exists():
            failure = build.as_build_failure(
                detail="llvm build produced no binary",
                fallback="llvm build failed",
            )
            return failure
        return _guarded_run(
            [str(binary)],
            prefix="MOLT_COMPAT_LLVM_RUN",
            env=env,
            budget=context.budget,
            backend=self.name,
            phase="first_run",
            cwd=str(_REPO_ROOT),
        )


# ---------------------------------------------------------------------------
# Exact twins
# ---------------------------------------------------------------------------

# Backend pairs that run the same frontend output, code generator and runtime
# bytes and differ only in who owns the machine code. A twin pair must agree on
# stdout under the file's own comparison mode (tests/molt_diff.py), exactly on
# stderr and exit status, after twin_stable_text removes run-to-run text; a
# build that succeeds for one twin must succeed for the other
# (docs/design/dev_jit_tier.md, "Verification").
EXACT_TWIN_BACKENDS: frozenset[frozenset[str]] = frozenset(
    {frozenset({"native", "jit"})}
)


def exact_twins(first: str, second: str) -> bool:
    return frozenset({first, second}) in EXACT_TWIN_BACKENDS


# Text that differs between two runs of one executable, so it carries no
# code-owner fact: heap addresses in default reprs (address-space layout
# randomization) and the OS thread id that Rust prints for a panic.
_PROCESS_VOLATILE_TEXT = (
    (re.compile(r" at 0x[0-9a-fA-F]+>"), " at 0x...>"),
    (re.compile(r"(thread '[^']*') \(\d+\) panicked"), r"\1 panicked"),
)


def twin_stable_text(text: str) -> str:
    """``text`` without the parts any two runs of one program may differ in."""
    for pattern, replacement in _PROCESS_VOLATILE_TEXT:
        text = pattern.sub(replacement, text)
    return text


# ---------------------------------------------------------------------------
# JIT adapter (development JIT tier, HF-371)
# ---------------------------------------------------------------------------


@dataclass
class JitAdapter:
    """The native program run by molt-jit from local bodies and shared images.

    The JIT and native adapters share frontend lowering, native codegen and
    the runtime and stdlib image producers. This adapter runs the JIT launch
    contract, including its start receipt.
    """

    name: str = "jit"

    def availability(self, budget: ItemBudget | None = None) -> BackendAvailability:
        # The JIT tier's one admission (molt.cli.run_tier), for this host.
        refusal = jit_tier_refusal(
            target=TargetKind.NATIVE, codegen_backend="cranelift"
        )
        if refusal is not None:
            return BackendAvailability(
                available=False, reason=f"the JIT tier does not support {refusal}"
            )
        return BackendAvailability(available=True)

    def build_and_run(
        self,
        file_path: str,
        *,
        context: BackendExecutionContext,
    ) -> BackendResult:
        if context.budget.expired():
            return context.budget.exhausted_result(build_failed=True)
        return _with_adapter_scratch(
            self.name,
            file_path,
            lambda out_dir: self._build_and_run_owned(
                file_path, context=context, out_dir=out_dir
            ),
            environment=context.environment,
        )

    def _build_and_run_owned(
        self, file_path: str, *, context: BackendExecutionContext, out_dir: Path
    ) -> BackendResult:
        env = _cross_build_env(context)
        image = out_dir / f"{Path(file_path).stem}_molt{JIT_IMAGE_SUFFIX}"
        build = _guarded_run(
            _build_cmd(
                file_path,
                "native",
                out_dir,
                context,
                extra_build_args=["--emit", "jit", "--output", str(image), "--json"],
            ),
            prefix="MOLT_COMPAT_JIT_BUILD",
            env=compiler_environment(context, env),
            budget=context.budget,
            backend=self.name,
            phase="build",
            cwd=str(_REPO_ROOT),
        )
        runner: str | None = None
        if build.returncode == 0 and build.stdout:
            try:
                payload = json.loads(build.stdout)
            except json.JSONDecodeError:
                payload = None
            artifacts = (
                payload.get("data", {}).get("artifacts", {})
                if isinstance(payload, dict)
                else {}
            )
            candidate = artifacts.get("runner") if isinstance(artifacts, dict) else None
            runner = candidate if isinstance(candidate, str) else None
        if build.returncode != 0 or runner is None or not image.exists():
            return build.as_build_failure(
                detail="jit build produced no JIT image",
                fallback="jit build failed",
                json_output=True,
            )
        receipt = out_dir / "jit-start-receipt.json"
        run = _guarded_run(
            jit_runner_argv(runner, str(image), [], start_receipt=str(receipt)),
            prefix="MOLT_COMPAT_JIT_RUN",
            env=env,
            budget=context.budget,
            backend=self.name,
            phase="run",
            cwd=str(_REPO_ROOT),
        )
        if jit_program_started(receipt):
            return run
        # The runner compiles the program before it starts it. A failure there
        # is a failed build, as an AOT build that fails in code generation is.
        return run.as_build_failure(
            detail="molt-jit did not start the program",
            fallback="jit compilation failed",
        )


ALL_BACKENDS = test_policy.ALL_BACKENDS


def build_registry(run_molt: RunMoltCallable) -> dict[str, BackendAdapter]:
    """Build the adapter registry, wiring the native adapter to molt_diff.run_molt.

    `run_molt` is injected (not imported) so this module has no import cycle with
    tests/molt_diff.py.
    """
    return {
        "native": NativeAdapter(run_molt=run_molt),
        "wasm": WasmAdapter(),
        "llvm": LlvmAdapter(),
        "jit": JitAdapter(),
    }


def normalize_targets(raw_targets: list[str]) -> list[str]:
    """Resolve a user --target list into a deduplicated, ordered backend list.

    Accepts the alias "all" (expands to ALL_BACKENDS) and rejects unknown
    backends loudly (fail-closed — never silently drop a requested backend).
    """
    out: list[str] = []
    for raw in raw_targets:
        for tok in str(raw).split(","):
            name = tok.strip().lower()
            if not name:
                continue
            if name == "all":
                for b in ALL_BACKENDS:
                    if b not in out:
                        out.append(b)
                continue
            if name not in ALL_BACKENDS:
                raise ValueError(
                    f"unknown --target backend {name!r}; "
                    f"choose from {list(ALL_BACKENDS)} or 'all'"
                )
            if name not in out:
                out.append(name)
    return out or ["native"]

import argparse
import atexit
import datetime as dt
import hashlib
import importlib.util
import json
import os
import platform
import shlex
import shutil
import statistics
import subprocess
import sys
import threading
from typing import Any, Literal
import time
import uuid
from dataclasses import asdict, dataclass, field, replace
from collections import deque
from collections.abc import Callable, Mapping, MutableMapping
from contextlib import ExitStack
from pathlib import Path

_REPO_ROOT = Path(__file__).resolve().parents[1]
if str(_REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(_REPO_ROOT))

from tools.import_file import bind_repository_imports  # noqa: E402

bind_repository_imports(__file__)

REPO_ROOT = Path(__file__).resolve().parents[1]
TOOLS_ROOT = Path(__file__).resolve().parent
SRC_ROOT = REPO_ROOT / "src"
BENCH_RESULTS_DIR = REPO_ROOT / "bench" / "results"
DEFAULT_BASELINE_PATH = BENCH_RESULTS_DIR / "baseline.json"
DEFAULT_BATCH_BUILD_TIMEOUT_S = 600.0
MAX_FAILURE_MESSAGE_CHARS = 4000


def validate_build_timeout(value: float | str) -> float:
    message = (
        "build timeout must be positive and finite and at most "
        f"{threading.TIMEOUT_MAX} seconds on this platform"
    )
    try:
        seconds = float(value)
    except (OverflowError, TypeError, ValueError) as exc:
        raise ValueError(message) from exc
    if isinstance(value, bool) or not 0 < seconds <= threading.TIMEOUT_MAX:
        raise ValueError(message)
    return seconds


def _platform_label() -> str:
    machine = platform.machine() or "unknown-machine"
    return f"{sys.platform}-{machine}"


def _append_event_jsonl(path: Path, payload: dict[str, object]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("a", encoding="utf-8") as handle:
        handle.write(json.dumps(payload, sort_keys=True) + "\n")


from tools.batch_compile_client import (  # noqa: E402
    BatchCompileProtocolError,
    BatchCompileRequestCustody,
    BatchCompileResponse,
    BatchCompileServerClient,
)
from tools.bench_metadata import benchmark_reference_contract  # noqa: E402
from tools.safe_run import CapturedStreamIdentity, observed_run_outcome  # noqa: E402
from tools import harness_memory_guard  # noqa: E402
from tools import memory_guard  # noqa: E402
from tools.memory_guard_core import harness_outcomes  # noqa: E402
from tools import bench_suites  # noqa: E402
from tools import bench_reporting  # noqa: E402
from tools.bench_evidence import (  # noqa: E402
    AdmittedBenchmarkWorkload,
    BenchmarkOracleMismatch,
    admit_benchmark_workload,
)

MAX_FAILURE_DETAIL_RECORDS = bench_reporting.MAX_FAILURE_DETAIL_RECORDS
from tools import perf_authority  # noqa: E402
from molt.default_paths import expand_user_path  # noqa: E402
from molt.process_environment import ProcessEnvironment, ProcessEnvironmentBuilder  # noqa: E402
from molt.python_interpreter import PythonInterpreter  # noqa: E402
from molt.cli.build_request import build_request_to_payload  # noqa: E402
from molt import backend_daemon_custody as daemon_custody  # noqa: E402
from molt.dx import (  # noqa: E402
    artifact_root as dx_artifact_root,
    CANONICAL_RUN_ENV_KEYS,
    DxConfigError,
    checkout_custody,
    RunContext,
    scratch_dir,
)

from molt.path_custody import host_path_is_within  # noqa: E402
from molt.temporary_artifacts import OwnedTemporaryDirectory  # noqa: E402
from molt.node_runtime import NodeExecutionPlan, admit_node_execution  # noqa: E402
from molt.wasm_artifact import (  # noqa: E402
    wasm_runtime_manifest_entry_path,
    wasm_runtime_manifest_path,
)

from molt.harness_conformance import (  # noqa: E402
    build_molt_conformance_env,
)

# Default scratch for benchmark builds outside a canonical bench env.
BENCH_TMP_ROOT = scratch_dir(REPO_ROOT, "bench")

SUPER_SAMPLES = 10

BENCHMARKS = bench_suites.BENCHMARKS
SMOKE_BENCHMARKS = bench_suites.SMOKE_BENCHMARKS
WS_BENCHMARKS = bench_suites.WS_BENCHMARKS
DYNAMIC_BUILTIN_SLICES = bench_suites.DYNAMIC_BUILTIN_SLICES
MOLT_ARGS_BY_BENCH = bench_suites.MOLT_ARGS_BY_BENCH
molt_args_for_benchmark = bench_suites.molt_args_for_benchmark

CODON_BENCH_RUNTIME_ARGS_BY_NAME = {
    "binary_trees.py": ["20"],
    "chaos.py": ["{DEVNULL}"],
    "fannkuch.py": ["11"],
    "nbody.py": ["10000000"],
    "set_partition.py": ["15"],
    "primes.py": ["100000"],
    "taq.py": ["{TAQ_FILE}"],
    "word_count.py": ["{WORD_FILE}"],
}


@dataclass(frozen=True)
class BenchRunner:
    cmd: list[str]
    script: str | None
    env: Mapping[str, str]
    temp_dir: OwnedTemporaryDirectory | None
    build_s: float = 0.0
    size_kb: float | None = None


def _new_bench_temp(root: Path, env: Mapping[str, str]) -> OwnedTemporaryDirectory:
    root = _admit_bench_output(root, env, option="temporary directory")
    root.mkdir(parents=True, exist_ok=True)
    return OwnedTemporaryDirectory(prefix="molt-bench-", dir=root)


def _cleanup_bench_temp(
    owner: OwnedTemporaryDirectory, primary: BaseException | None = None
) -> None:
    try:
        owner.cleanup()
    except BaseException as cleanup_error:
        retained_error = cleanup_error if primary is None else primary
        owners = getattr(retained_error, "benchmark_temporary_directories", ())
        if not any(existing is owner for existing in owners):
            retained_error.benchmark_temporary_directories = (*owners, owner)
        if primary is not None:
            primary.add_note(
                f"benchmark scratch cleanup failed for {owner.name}: {cleanup_error!r}"
            )
            raise primary
        raise


@dataclass(frozen=True)
class MoltBinary:
    path: Path
    temp_dir: OwnedTemporaryDirectory
    build_s: float
    size_kb: float
    build_observation: dict[str, Any] | None = None
    manifest_path: Path | None = None
    guest_stderr_path: Path | None = None


@dataclass(frozen=True)
class MoltInvocation:
    command: tuple[str, ...]
    environment: ProcessEnvironment
    guest_stderr_path: Path | None = None
    execution_host: NodeExecutionPlan | None = None


def molt_binary_invocation(
    binary: MoltBinary,
    environment: Mapping[str, str],
    *,
    execution_host: NodeExecutionPlan | None = None,
) -> MoltInvocation:
    """Bind an artifact to its admitted host; never reselect a Node per cell."""
    if binary.manifest_path is None:
        if execution_host is not None:
            raise ValueError("native benchmark must not carry a Node execution host")
        return MoltInvocation((str(binary.path),), ProcessEnvironment(environment))
    if execution_host is None:
        raise ValueError("WASM benchmark requires an admitted Node execution host")
    execution_host.verify()
    env = _wasm_benchmark_run_env(environment)
    if binary.guest_stderr_path is None:
        raise ValueError("WASM benchmark artifact lacks its owned guest stderr capture")
    return MoltInvocation(
        (
            str(execution_host.runtime.path),
            str(REPO_ROOT / "wasm/run_wasm.js"),
            "--guest-stderr",
            str(binary.guest_stderr_path),
            "--",
            str(binary.manifest_path),
        ),
        env,
        binary.guest_stderr_path,
        execution_host,
    )


def _wasm_benchmark_run_env(environment: Mapping[str, str]) -> ProcessEnvironment:
    env = ProcessEnvironmentBuilder(environment)
    # A WASM guest has no host-Python dependency. Node policy must be the public
    # runner's policy, not inherited engine flags or warning suppression.
    for key in (
        "PYTHONPATH",
        "PYTHONHOME",
        "PYTHONHASHSEED",
        "PYTHONUNBUFFERED",
        "NODE_OPTIONS",
        "NODE_NO_WARNINGS",
        "MOLT_RUNTIME_WASM",
        "MOLT_WASM_LINKED",
        "MOLT_WASM_MANIFEST_PATH",
    ):
        env.pop(key, None)
    return ProcessEnvironment(env)


def admit_wasm_execution(environment: Mapping[str, str]) -> NodeExecutionPlan:
    return admit_node_execution(
        source_root=REPO_ROOT,
        environment=_wasm_benchmark_run_env(environment),
        guard_prefix="MOLT_BENCH",
    )


def _resolve_wasm_benchmark_output(payload: dict) -> tuple[Path, Path]:
    """Consume the compiler's linked deployment result, never scan scratch."""
    data = payload.get("data")
    artifacts = data.get("artifacts") if isinstance(data, dict) else None
    if not isinstance(artifacts, dict):
        raise ValueError("WASM build result is missing deployment artifacts")
    linked = artifacts.get("linked_wasm")
    manifest = artifacts.get("manifest")
    if not isinstance(linked, str) or not isinstance(manifest, str):
        raise ValueError("WASM build requires linked_wasm and manifest artifacts")
    linked_path, manifest_path = Path(linked), Path(manifest)
    if not linked_path.is_absolute() or not manifest_path.is_absolute():
        raise ValueError("WASM deployment artifact paths must be absolute")
    manifest_data = json.loads(manifest_path.read_text(encoding="utf-8"))
    if not isinstance(manifest_data, dict) or manifest_data.get("mode") != "linked":
        raise ValueError("WASM benchmark requires a linked execution manifest")
    if (
        wasm_runtime_manifest_path(linked_path).resolve() != manifest_path.resolve()
        or wasm_runtime_manifest_entry_path(manifest_path).resolve()
        != linked_path.resolve()
        or not linked_path.is_file()
    ):
        raise ValueError("WASM execution manifest does not select the linked artifact")
    # --linked --require-linked selects one deployed module, including runtime.
    # The runner checks its declared size and digest before executing the bytes.
    return linked_path, manifest_path


@dataclass(frozen=True)
class _RunResult:
    returncode: int
    stdout: str = ""
    stderr: str = ""
    child_returncode: int | None = None
    infrastructure_failure: memory_guard.GuardInfrastructureFailure | None = None


@dataclass(frozen=True)
class RunSample:
    elapsed_s: float
    stdout: str
    stderr: str


@dataclass(frozen=True)
class MoltFailure:
    phase: str
    status: str
    returncode: int | None
    timed_out: bool
    elapsed_s: float | None
    detail: str | None = None
    message: str | None = None
    stdout: str = ""
    stderr: str = ""
    signal: dict[str, object] | None = None
    guard_violation: dict[str, object] | None = None
    orphaned_process_groups: tuple[int, ...] = ()
    log_refs: tuple[dict[str, str], ...] = ()
    child_returncode: int | None = None
    infrastructure_failure: memory_guard.GuardInfrastructureFailure | None = None
    stdout_identity: CapturedStreamIdentity | None = None
    stderr_identity: CapturedStreamIdentity | None = None


@dataclass(frozen=True)
class SampleBatch:
    samples: list[RunSample]
    ok: bool
    warmup_samples: list[RunSample] = field(default_factory=list)
    failure: MoltFailure | None = None

    @property
    def times_s(self) -> list[float]:
        return [sample.elapsed_s for sample in self.samples] if self.ok else []

    @property
    def warmup_times_s(self) -> list[float]:
        return [sample.elapsed_s for sample in self.warmup_samples]


def _enable_line_buffering() -> None:
    for stream in (sys.stdout, sys.stderr):
        try:
            stream.reconfigure(line_buffering=True)
        except AttributeError:
            continue


def _run_cmd(
    cmd: list[str],
    env: Mapping[str, str],
    *,
    capture: bool,
    tty: bool,
    limits: harness_memory_guard.HarnessMemoryLimits | None = None,
) -> _RunResult:
    resolved_limits = limits or harness_memory_guard.limits_from_env("MOLT_BENCH", env)
    if tty and not capture:
        print(
            "TTY mode requested; using guarded subprocess mode.",
            file=sys.stderr,
        )
    res = harness_memory_guard.guarded_completed_process(
        cmd,
        prefix="MOLT_BENCH",
        env=env,
        capture_output=capture,
        limits=resolved_limits,
    )
    return _RunResult(
        res.returncode,
        res.stdout or "",
        res.stderr or "",
        child_returncode=getattr(res, "child_returncode", None),
        infrastructure_failure=getattr(res, "infrastructure_failure", None),
    )


def _git_rev() -> str | None:
    try:
        res = subprocess.run(
            ["git", "rev-parse", "HEAD"],
            capture_output=True,
            text=True,
            check=False,
            encoding="utf-8",
        )
    except OSError:
        return None
    if res.returncode != 0:
        return None
    return res.stdout.strip() or None


def _prepend_pythonpath(
    env: ProcessEnvironmentBuilder, path: str
) -> ProcessEnvironmentBuilder:
    current = env.get("PYTHONPATH", "")
    env["PYTHONPATH"] = f"{path}{os.pathsep}{current}" if current else path
    return env


def _base_python_env() -> ProcessEnvironmentBuilder:
    env = ProcessEnvironmentBuilder(os.environ)
    env.setdefault("PYTHONHASHSEED", "0")
    env.setdefault("PYTHONUNBUFFERED", "1")
    return _prepend_pythonpath(env, "src")


def _canonical_interpreter(executable: str) -> str:
    """Resolve the CPython baseline interpreter to an absolute, existing path.

    Delegates to the single source of truth in `harness_memory_guard` so the
    bench and the startup/size audit canonicalize the baseline identically and
    a relative `.venv/bin/python3` form can never reach the guard's spawn
    boundary (where it would be mis-resolved against the child cwd).
    """
    return harness_memory_guard.canonical_interpreter(executable)


def _select_cpython_reference() -> PythonInterpreter:
    """Admit the guest's exact managed reference independently of the harness."""
    from molt.python_environment_identity import PythonIdentityVerifier
    from molt.python_interpreter import resolve_benchmark_python

    with PythonIdentityVerifier() as verifier:
        return resolve_benchmark_python(verifier=verifier, cwd=REPO_ROOT)


def _backend_daemon_record_payload(
    record: daemon_custody.BackendDaemonIdentityRecord,
) -> dict[str, object]:
    identity = record.identity
    return {
        "identity_path": str(record.path),
        "pid": identity.pid,
        "socket_path": str(identity.socket_path),
        "project_root": str(identity.project_root),
        "cargo_profile": identity.cargo_profile,
        "config_digest": identity.config_digest,
        "backend_bin": str(identity.backend_bin),
        "created_at": identity.created_at,
        "command": identity.command,
    }


def _backend_daemon_cleanup_log_path(env: Mapping[str, str]) -> Path | None:
    raw_path = env.get("MOLT_BENCH_DAEMON_CLEANUP_LOG", "").strip()
    if not raw_path:
        return None
    path = Path(raw_path).expanduser()
    return _admit_bench_output(
        path if path.is_absolute() else REPO_ROOT / path,
        env,
        option="MOLT_BENCH_DAEMON_CLEANUP_LOG",
    )


def _record_backend_daemon_cleanup_event(
    env: Mapping[str, str],
    event: dict[str, object],
) -> None:
    log_path = _backend_daemon_cleanup_log_path(env)
    if log_path is None:
        return
    _append_event_jsonl(log_path, event)


def _prune_backend_daemons(env: Mapping[str, str] | None = None) -> int:
    prune_env = env if env is not None else _canonical_bench_env()
    event: dict[str, object] = {
        "schema_version": 1,
        "event": "bench_backend_daemon_cleanup",
        "recorded_at": dt.datetime.now(dt.timezone.utc).isoformat(),
        "reason": prune_env.get("MOLT_BENCH_DAEMON_CLEANUP_REASON", "bench_prune"),
        "session_id": prune_env.get("MOLT_SESSION_ID", ""),
        "project_root": str(REPO_ROOT),
        "status": "ok",
        "terminated": [],
        "terminated_count": 0,
    }
    if os.name != "posix":
        event["status"] = "unsupported"
        event["detail"] = "backend_daemon_posix_signal_custody_unavailable"
        _record_backend_daemon_cleanup_event(prune_env, event)
        return 0
    try:
        terminated = daemon_custody.terminate_backend_daemons_for_session(
            prune_env,
            project_root=REPO_ROOT,
            grace=0.75,
        )
    except Exception as exc:  # noqa: BLE001
        event["status"] = "failed"
        event["error"] = str(exc)
        _record_backend_daemon_cleanup_event(prune_env, event)
        raise
    event["terminated"] = [
        _backend_daemon_record_payload(record) for record in terminated
    ]
    event["terminated_count"] = len(terminated)
    _record_backend_daemon_cleanup_event(prune_env, event)
    return len(terminated)


def _is_codon_bench_script(script: str) -> bool:
    normalized = Path(script).as_posix()
    return "codon_benchmarks/bench/codon/" in normalized


def _default_codon_taq_file() -> Path:
    explicit = os.environ.get("MOLT_BENCH_CODON_TAQ_FILE")
    if explicit:
        return Path(explicit).expanduser().resolve()
    repo_sample = (
        REPO_ROOT
        / "bench"
        / "friends"
        / "repos"
        / "codon_benchmarks"
        / "bench"
        / "data"
        / "taq.txt"
    )
    if repo_sample.exists():
        return repo_sample.resolve()
    env = _canonical_bench_env()
    bench_tmp_root = _bench_tmp_root(env)
    generated = bench_tmp_root / "molt_codon_taq_sample.txt"
    if generated.exists():
        return generated.resolve()
    generated = _admit_bench_output(generated, env, option="Codon generated sample")
    lines = ["timestamp|source|symbol|price|volume\n"]
    symbols = ("AAPL", "MSFT", "GOOG")
    for i in range(6000):
        timestamp = 1_700_000_000_000 + (i * 1_000_000)
        symbol = symbols[i % len(symbols)]
        volume = 100 + (i % 97)
        lines.append(f"{timestamp}|Q|{symbol}|0|{volume}\n")
    generated.write_text("".join(lines), encoding="utf-8")
    return generated.resolve()


def _default_codon_word_file() -> Path:
    explicit = os.environ.get("MOLT_BENCH_CODON_WORD_FILE")
    if explicit:
        return Path(explicit).expanduser().resolve()
    return _default_codon_taq_file()


def resolve_benchmark_run_args(script: str) -> list[str]:
    application_args = bench_suites.application_run_args(script)
    if application_args:
        return application_args
    if not _is_codon_bench_script(script):
        return []
    args = CODON_BENCH_RUNTIME_ARGS_BY_NAME.get(Path(script).name, [])
    resolved: list[str] = []
    for arg in args:
        if arg == "{DEVNULL}":
            resolved.append(os.devnull)
        elif arg == "{TAQ_FILE}":
            resolved.append(str(_default_codon_taq_file()))
        elif arg == "{WORD_FILE}":
            resolved.append(str(_default_codon_word_file()))
        else:
            resolved.append(arg)
    return resolved


def measure_runtime(
    cmd_args,
    script=None,
    env=None,
    run_args=None,
    timeout_s: float | None = None,
    label: str | None = None,
    limits: harness_memory_guard.HarnessMemoryLimits | None = None,
    cwd: Path | None = None,
) -> RunSample | MoltFailure:
    full_cmd = cmd_args + ([script] if script else [])
    if run_args:
        full_cmd.extend(run_args)
    return _measure_runtime_command(
        full_cmd, env=env, label=label, timeout_s=timeout_s, limits=limits, cwd=cwd
    )


def _resolve_molt_output(payload: dict) -> Path | None:
    output_str = payload.get("data", {}).get("output") or payload.get("output")
    if not output_str:
        return None
    output_path = Path(output_str)
    if output_path.exists():
        return output_path
    fallback = output_path.with_suffix(".exe")
    if fallback.exists():
        return fallback
    return None


def _bench_session_id(env: Mapping[str, str] | None = None) -> str | None:
    """The caller's pinned session, or None to share the warm Cargo target."""
    source = env if env is not None else os.environ
    return source.get("MOLT_SESSION_ID", "").strip() or None


def _bench_tmp_root(env: Mapping[str, str]) -> Path:
    explicit = env.get("MOLT_BENCH_TMP_ROOT", "").strip()
    if explicit:
        return Path(explicit).expanduser().resolve()
    tmp_root = env.get("MOLT_DIFF_TMPDIR") or env.get("TMPDIR")
    if tmp_root:
        return Path(tmp_root).expanduser().resolve() / "bench"
    return scratch_dir(REPO_ROOT, "bench", env)


def _canonical_bench_env(
    base_env: Mapping[str, str] | None = None, *, create_dirs: bool = True
) -> ProcessEnvironment:
    env = ProcessEnvironmentBuilder(os.environ if base_env is None else base_env)
    _admit_bench_env_outputs(env)
    explicit_canonical_keys = {key for key in CANONICAL_RUN_ENV_KEYS if env.get(key)}
    for key, value in build_molt_conformance_env(
        REPO_ROOT,
        _bench_session_id(env),
        env,
    ).items():
        if key not in CANONICAL_RUN_ENV_KEYS:
            env[key] = value
    force_default_keys = tuple(
        key
        for key in CANONICAL_RUN_ENV_KEYS
        if key not in explicit_canonical_keys
        and key not in {"MOLT_EXT_ROOT", "MOLT_SESSION_ID"}
    )
    env = RunContext(
        REPO_ROOT,
        session_prefix="bench",
        prefer_external_artifacts=True,
    ).canonical_env(
        env,
        create_dirs=create_dirs,
        force_default_keys=force_default_keys,
    )
    env = env.updated(
        {
            "MOLT_BENCH_TMP_ROOT": str(
                _admit_bench_output(
                    _bench_tmp_root(env), env, option="MOLT_BENCH_TMP_ROOT"
                )
            )
        }
    )
    if create_dirs:
        _bench_tmp_root(env).mkdir(parents=True, exist_ok=True)
    return env


def _admit_bench_output(path: Path, env: Mapping[str, str], *, option: str) -> Path:
    """Validate a write destination using the same checkout custody as the run."""
    destination = path.expanduser().resolve()
    custody = checkout_custody(REPO_ROOT, env)
    if custody.source_only and host_path_is_within(destination, custody.source_root):
        raise DxConfigError(
            f"source-only checkout cannot own benchmark {option}: {destination}; "
            "select a destination outside the checkout under the admitted artifact root"
        )
    return destination


def _admit_bench_env_outputs(env: MutableMapping[str, str]) -> None:
    # Validate inherited non-DX output selections before canonical_env creates
    # directories. Diagnostic paths use the harness's repository-relative rule;
    # the explicit scratch path keeps its existing working-directory rule.
    for key in (
        "MOLT_BENCH_TMP_ROOT",
        "MOLT_GUARD_PROFILE_LOG",
        "MOLT_BENCH_DAEMON_CLEANUP_LOG",
    ):
        raw = env.get(key, "").strip()
        if raw:
            path = Path(raw).expanduser()
            if key != "MOLT_BENCH_TMP_ROOT" and not path.is_absolute():
                path = REPO_ROOT / path
            env[key] = str(_admit_bench_output(path, env, option=key))


def _admit_bench_guard_artifacts(
    artifact_root: Path, env: MutableMapping[str, str]
) -> dict[str, str]:
    root = _admit_bench_output(artifact_root, env, option="artifact_root")
    artifacts = bench_reporting.bench_guard_artifacts(root)
    if env.get("MOLT_GUARD_PROFILE_LOG", "").strip():
        artifacts["harness_command_profile_jsonl"] = str(
            harness_memory_guard.command_profile_log_path(env, repo_root=REPO_ROOT)
        )
    cleanup_path = _backend_daemon_cleanup_log_path(env)
    if cleanup_path is not None:
        artifacts["backend_daemon_cleanup_jsonl"] = str(cleanup_path)
    # Each file is admitted separately: an existing file symlink can escape an
    # otherwise admitted parent directory. The formatter remains the sole path
    # layout authority, shared with the report projection.
    artifacts = {
        key: str(_admit_bench_output(Path(value), env, option=key))
        for key, value in artifacts.items()
    }
    env["MOLT_GUARD_PROFILE_LOG"] = artifacts["harness_command_profile_jsonl"]
    env["MOLT_BENCH_DAEMON_CLEANUP_LOG"] = artifacts["backend_daemon_cleanup_jsonl"]
    return artifacts


def _molt_build_cmd(build_profile: str) -> list[str]:
    """Return the command prefix for invoking the Molt compiler.

    Benchmarks inherit the exact interpreter running the harness.  That keeps
    Windows custody single-owner: no nested ``uv run`` launcher can create a
    second Python process tree with a different hash-seed/bootstrap contract.
    """
    return [
        sys.executable,
        "-m",
        "molt.cli",
        "build",
        "--build-profile",
        build_profile,
    ]


class _BenchBatchBuildServer:
    """Own the clients and their lane guard after the first payload is admitted."""

    def __init__(
        self,
        env: Mapping[str, str],
        *,
        borrowed_sentinel: harness_memory_guard.RepoProcessMemorySentinel | None = None,
    ) -> None:
        self._env = ProcessEnvironment(env)
        self._borrowed_sentinel = borrowed_sentinel
        self._owned_sentinel: harness_memory_guard.RepoProcessMemorySentinel | None = (
            None
        )
        self._guard_started = False
        self._guard_context = harness_memory_guard.HarnessExecutionContext.from_env(
            "MOLT_BENCH",
            self._env,
            repo_root=REPO_ROOT,
        )
        self._limits = self._guard_context.limits
        # One source cwd is one import-resolution domain. Keep a bounded
        # working set of projects, rather than leaking the controller cwd into
        # packaged applications or spawning a compiler for every build request.
        self._clients: dict[Path, BatchCompileServerClient] = {}

    def start(self, source_cwd: Path | None = None) -> BatchCompileServerClient:
        project = _benchmark_project_root(source_cwd, self._env)
        if project in self._clients:
            client = self._clients.pop(project)
            self._clients[project] = client
            return client
        if len(self._clients) == 2:
            oldest = next(iter(self._clients))
            self._clients[oldest].close(force=False, timeout=5.0)
            del self._clients[oldest]
        if self._borrowed_sentinel is None and not self._guard_started:
            self._owned_sentinel = self._guard_context.start_repo_sentinel(
                label="molt_bench_batch_server",
                drain_until_clean_sec=0.1,
                drain_max_runtime_sec=2.0,
            )
            self._guard_started = True
            if self._owned_sentinel is not None:
                # Register before the clients so their own exit handlers get
                # the first chance to close, then retry and drain the lane.
                atexit.register(self.close, force=True)
        launch_context = replace(
            self._guard_context,
            env=self._guard_context.env.updated({"MOLT_PROJECT_ROOT": str(project)}),
        )
        client = BatchCompileServerClient(
            [
                sys.executable,
                "-m",
                "molt.cli",
                "internal-batch-build-server",
            ],
            cwd=project,
            env=launch_context.env,
            guard_context=launch_context,
            reader_name="molt-bench-batch-server-reader",
            borrowed_sentinel=self._borrowed_sentinel or self._owned_sentinel,
            start_local_sentinel=False,
        )
        self._clients[project] = client
        return client

    def request_build(
        self,
        params: dict[str, object],
        *,
        env_overrides: Mapping[str, str],
        timeout_s: float,
        source_cwd: Path | None = None,
    ) -> dict[str, object]:
        client = self.start(source_cwd)
        return client.request(
            "build", params=params, env_overrides=env_overrides, timeout=timeout_s
        )

    def close(self, *, force: bool = False) -> None:
        primary: Exception | None = None
        for project, client in tuple(self._clients.items()):
            try:
                client.close(force=force, timeout=5.0)
            except Exception as exc:
                if primary is None:
                    primary = exc
                else:
                    primary.add_note(f"additional project client cleanup failed: {exc}")
            else:
                del self._clients[project]
        if primary is not None:
            raise primary
        if self._owned_sentinel is not None:
            self._owned_sentinel.__exit__(None, None, None)
            self._owned_sentinel = None
            atexit.unregister(self.close)
        self._guard_started = False

    def restart(self, source_cwd: Path | None = None) -> None:
        project = _benchmark_project_root(source_cwd, self._env)
        client = self._clients.get(project)
        if client is not None:
            client.close(force=True, timeout=5.0)
            del self._clients[project]
        self.start(project)


def _benchmark_project_root(source_cwd: Path | None, env: Mapping[str, str]) -> Path:
    if source_cwd is not None:
        return source_cwd.resolve()
    explicit = env.get("MOLT_PROJECT_ROOT")
    if explicit:
        root = expand_user_path(explicit, environment=env)
        return (root if root.is_absolute() else REPO_ROOT / root).resolve()
    return REPO_ROOT.resolve()


@dataclass(frozen=True)
class CrossTarget:
    """A native target triple other than the host's: the build runs here and
    the binary runs on an inventory host (tools/perf_instructions.py)."""

    triple: str

    def __post_init__(self) -> None:
        from molt.native_target import NativeTargetSpec

        NativeTargetSpec(self.triple)  # admits the triple or raises


BenchBuildTarget = Literal["native", "wasm"] | CrossTarget


def _admit_build_target(build_target: BenchBuildTarget) -> None:
    if not isinstance(build_target, CrossTarget) and build_target not in {
        "native",
        "wasm",
    }:
        raise ValueError(f"unsupported benchmark build target: {build_target}")


def _molt_build_arguments(
    *,
    script: str,
    out_dir: Path,
    build_profile: str,
    extra_args: list[str] | None,
    use_molt_build_cache: bool = True,
    build_target: BenchBuildTarget = "native",
) -> list[str]:
    _admit_build_target(build_target)
    # Recipes may select semantics, not replace the measured deployment or
    # redirect its artifacts. The public parser owns option values and defaults.
    options = {
        "--python-version",
        "--type-hints",
        "--backend",
        "--stdlib-profile",
        "--capabilities",
    }
    remaining = deque(extra_args or ())
    while remaining:
        arg = remaining.popleft()
        option, separator, _value = arg.partition("=")
        if option not in options:
            raise ValueError(f"unsupported benchmark Molt build arg: {arg}")
        if not separator:
            if not remaining:
                raise ValueError(f"{option} requires a value")
            remaining.popleft()
    return [
        "--build-profile",
        build_profile,
        "--target",
        build_target.triple if isinstance(build_target, CrossTarget) else build_target,
        "--no-trusted" if build_target == "wasm" else "--trusted",
        "--linked" if build_target == "wasm" else "--no-linked",
        "--require-linked" if build_target == "wasm" else "--no-require-linked",
        "--json",
        "--cache" if use_molt_build_cache else "--rebuild",
        "--out-dir",
        str(out_dir),
        *(extra_args or ()),
        script,
    ]


def _molt_build_params(
    *,
    script: str,
    out_dir: Path,
    build_profile: str,
    extra_args: list[str] | None,
    env: Mapping[str, str],
    use_molt_build_cache: bool = True,
    build_target: BenchBuildTarget = "native",
    source_cwd: Path | None = None,
) -> dict[str, object]:
    # Keep metadata-only planning independent of the public build parser.
    from molt.cli.build_request_resolution import resolve_build_arguments

    arguments = _molt_build_arguments(
        script=script,
        out_dir=out_dir,
        build_profile=build_profile,
        extra_args=extra_args,
        use_molt_build_cache=use_molt_build_cache,
        build_target=build_target,
    )
    request = resolve_build_arguments(
        arguments,
        file_path=None,
        module=None,
        project_root=_benchmark_project_root(source_cwd, env),
        env=env,
    )
    # Project config must not redirect primary/link/IR outputs beyond the
    # harness-owned directory or turn an executable measurement into an emit.
    for field_name, value in (
        ("output", request.output),
        ("linked_output", request.linked_output),
        ("emit", request.emit),
        ("emit_ir", request.emit_ir),
    ):
        if value is not None:
            raise ValueError(f"benchmark project cannot configure {field_name}")
    return build_request_to_payload(request)


def _batch_response_completed_process(
    args: list[str], response: dict[str, object]
) -> subprocess.CompletedProcess[str]:
    returncode = response.get("returncode")
    if not isinstance(returncode, int):
        returncode = 0 if response.get("ok") is True else 1
    stdout = response.get("stdout")
    stderr = response.get("stderr")
    error = response.get("error")
    stderr_text = stderr if isinstance(stderr, str) else ""
    if isinstance(error, str) and error:
        stderr_text = f"{stderr_text}\n{error}" if stderr_text else error
    return subprocess.CompletedProcess(
        args=args,
        returncode=returncode,
        stdout=stdout if isinstance(stdout, str) else "",
        stderr=stderr_text,
    )


# molt.disk_capacity refuses a build the host cannot hold; the program is not
# at fault (classified infrastructure_error below).
HOST_CAPACITY_REJECTED = "host_capacity_rejected"
_BUILD_FAILURE_SIGNATURES: tuple[tuple[str, str], ...] = (
    ("capacity admission rejected", HOST_CAPACITY_REJECTED),
    ("native runtime staticlib build failed", "native_runtime_staticlib_build_failed"),
    ("backend daemon returned empty response", "backend_daemon_empty_response"),
    (
        "backend daemon died while request was in flight",
        "backend_daemon_died_in_flight",
    ),
    ("backend daemon process is not running", "backend_daemon_process_not_running"),
    ("backend daemon closed response pipe", "backend_daemon_closed_response_pipe"),
    ("batch compile server response timed out", "batch_server_response_timeout"),
    ("batch compile server closed response pipe", "batch_server_closed_response_pipe"),
    ("batch compile server process is not running", "batch_server_process_not_running"),
    (
        "batch compile server protocol state is unsynchronized",
        "batch_server_protocol_unsynchronized",
    ),
    ("batch compile response id mismatch", "batch_server_response_id_mismatch"),
    ("batch compile response must be an object", "batch_server_invalid_response_type"),
    ("invalid batch compile response json", "batch_server_invalid_json"),
)

_RUNTIME_FAILURE_SIGNATURES: tuple[tuple[str, str], ...] = (
    (
        "molt fatal: invalid object header before dec_ref",
        "molt_runtime_invalid_object_header_before_dec_ref",
    ),
    ("molt fatal:", "molt_runtime_fatal"),
)


def _rss_record_payload(
    record: memory_guard.RssViolation | None,
) -> dict[str, object] | None:
    if record is None:
        return None
    return {
        "pid": record.pid,
        "rss_kb": record.rss_kb,
        "rss_gb": record.rss_gb,
        "command": record.command,
        "scope": record.scope,
    }


def _failure_output(stdout: str | None, stderr: str | None) -> str:
    parts = [part.strip() for part in (stderr or "", stdout or "") if part.strip()]
    return "\n".join(parts)


def _bounded_failure_text(
    value: object,
    *,
    limit: int = MAX_FAILURE_MESSAGE_CHARS,
) -> str | None:
    if value is None:
        return None
    text = str(value)
    if not text:
        return None
    if len(text) <= limit:
        return text
    return f"... <truncated to last {limit} chars>\n{text[-limit:]}"


def _failure_message(stdout: str | None, stderr: str | None) -> str | None:
    output = _failure_output(stdout, stderr)
    if not output:
        return None
    return _bounded_failure_text(output)


def _runtime_build_failure_payload(
    stdout: str | None, stderr: str | None
) -> dict[str, object] | None:
    for stream in (stdout or "", stderr or ""):
        for raw in stream.splitlines():
            try:
                payload = json.loads(raw)
            except json.JSONDecodeError:
                continue
            if not isinstance(payload, dict):
                continue
            data = payload.get("data")
            if not isinstance(data, dict):
                continue
            failure = data.get("runtime_build_failure")
            if isinstance(failure, dict):
                return failure
    return None


def _failure_log_refs(
    stdout: str | None, stderr: str | None
) -> tuple[dict[str, str], ...]:
    failure = _runtime_build_failure_payload(stdout, stderr)
    if failure is None:
        return ()
    path = failure.get("evidence_path")
    if not isinstance(path, str) or not path:
        return ()
    return ({"kind": "native_runtime_build_failure", "path": path},)


def _failure_detail(phase: str, stdout: str | None, stderr: str | None) -> str | None:
    haystack = _failure_output(stdout, stderr).casefold()
    signatures = (
        _BUILD_FAILURE_SIGNATURES if phase == "build" else _RUNTIME_FAILURE_SIGNATURES
    )
    for needle, detail in signatures:
        if needle in haystack:
            return detail
    return None


def _resolved_molt_failure_phase(
    phase: str, stdout: str | None, stderr: str | None
) -> str:
    if phase == "run" and _failure_detail("build", stdout, stderr) is not None:
        return "build"
    return phase


def _classified_molt_failure(
    *,
    phase: str,
    returncode: int | None,
    stdout: str | None = None,
    stderr: str | None = None,
    elapsed_s: float | None,
    timed_out: bool = False,
    violation: memory_guard.RssViolation | None = None,
    orphaned_process_groups: tuple[int, ...] = (),
    child_returncode: int | None = None,
    infrastructure_failure: memory_guard.GuardInfrastructureFailure | None = None,
    default_status: str,
    detail: str | None = None,
    stdout_identity: CapturedStreamIdentity | None = None,
    stderr_identity: CapturedStreamIdentity | None = None,
) -> MoltFailure:
    if infrastructure_failure is None:
        phase = _resolved_molt_failure_phase(phase, stdout, stderr)
        signal_payload = (
            None if returncode is None else memory_guard.exit_signal_payload(returncode)
        )
        detail = detail or _failure_detail(phase, stdout, stderr)
    else:
        # Guard infrastructure is not evidence about the child, even when the
        # effective guard return code resembles a signal or output happens to
        # contain a build/runtime signature.
        signal_payload = None
    if infrastructure_failure is not None or (
        phase == "build" and detail == HOST_CAPACITY_REJECTED
    ):
        status = "infrastructure_error"
    elif violation is not None:
        status = "rss_limit_exceeded"
    elif timed_out:
        status = "timeout"
    elif signal_payload is not None:
        status = "signal_exit"
    elif (
        phase == "build"
        and detail is not None
        and detail.startswith(("backend_daemon_", "batch_server_"))
    ):
        status = "daemon_crash"
    elif phase == "run" and detail is not None and detail.startswith("molt_runtime_"):
        status = "runtime_crash"
    elif orphaned_process_groups:
        status = "orphaned_processes_cleaned"
    else:
        status = default_status
    return MoltFailure(
        phase=phase,
        status=status,
        returncode=returncode,
        timed_out=timed_out,
        elapsed_s=elapsed_s,
        detail=detail,
        message=_failure_message(stdout, stderr),
        stdout=stdout or "",
        stderr=stderr or "",
        signal=signal_payload,
        guard_violation=_rss_record_payload(violation),
        orphaned_process_groups=orphaned_process_groups,
        log_refs=_failure_log_refs(stdout, stderr),
        child_returncode=child_returncode,
        infrastructure_failure=infrastructure_failure,
        stdout_identity=stdout_identity,
        stderr_identity=stderr_identity,
    )


def classify_molt_process_failure(
    *,
    phase: str,
    returncode: int | None,
    stdout: str | None = None,
    stderr: str | None = None,
    elapsed_s: float | None,
    timed_out: bool = False,
    violation: memory_guard.RssViolation | None = None,
    orphaned_process_groups: tuple[int, ...] = (),
    child_returncode: int | None = None,
    infrastructure_failure: memory_guard.GuardInfrastructureFailure | None = None,
    default_status: str | None = None,
    stdout_identity: CapturedStreamIdentity | None = None,
    stderr_identity: CapturedStreamIdentity | None = None,
) -> MoltFailure:
    resolved_phase = (
        phase
        if infrastructure_failure is not None
        else _resolved_molt_failure_phase(phase, stdout, stderr)
    )
    return _classified_molt_failure(
        phase=resolved_phase,
        returncode=returncode,
        stdout=stdout,
        stderr=stderr,
        elapsed_s=elapsed_s,
        timed_out=timed_out,
        violation=violation,
        orphaned_process_groups=orphaned_process_groups,
        child_returncode=child_returncode,
        infrastructure_failure=infrastructure_failure,
        stdout_identity=stdout_identity,
        stderr_identity=stderr_identity,
        default_status=default_status
        or ("build_failed" if resolved_phase == "build" else "runtime_failed"),
    )


def _classified_molt_completed_failure(
    result: subprocess.CompletedProcess[str],
    *,
    phase: str,
    elapsed_s: float | None,
    default_status: str,
) -> MoltFailure:
    return _classified_molt_failure(
        phase=phase,
        returncode=getattr(result, "returncode", None),
        stdout=getattr(result, "stdout", None),
        stderr=getattr(result, "stderr", None),
        elapsed_s=elapsed_s,
        timed_out=bool(getattr(result, "timed_out", False)),
        violation=getattr(result, "violation", None),
        orphaned_process_groups=tuple(
            int(pgid) for pgid in getattr(result, "orphaned_process_groups", ()) or ()
        ),
        child_returncode=getattr(result, "child_returncode", None),
        infrastructure_failure=getattr(result, "infrastructure_failure", None),
        default_status=default_status,
    )


def _classified_molt_exception(
    *,
    phase: str,
    exc: BaseException,
    elapsed_s: float | None,
    default_status: str,
) -> MoltFailure:
    guarded_result = getattr(exc, "guarded_result", None)
    if guarded_result is not None:
        guarded_elapsed_s = getattr(guarded_result, "elapsed_s", None)
        return _classified_molt_completed_failure(
            guarded_result,
            phase=phase,
            elapsed_s=elapsed_s if guarded_elapsed_s is None else guarded_elapsed_s,
            default_status=default_status,
        )
    timed_out = isinstance(exc, (TimeoutError, subprocess.TimeoutExpired))
    return _classified_molt_failure(
        phase=phase,
        returncode=memory_guard.TIMEOUT_RETURN_CODE if timed_out else None,
        stderr=str(exc),
        elapsed_s=elapsed_s,
        timed_out=timed_out,
        default_status=default_status,
    )


def _batch_server_stream_failure(exc: BaseException) -> bool:
    if isinstance(exc, (BatchCompileProtocolError, TimeoutError)):
        return True
    if isinstance(exc, RuntimeError):
        message = str(exc).casefold()
        return message.startswith(("batch compile server ", "batch compile response "))
    return False


def _failure_has_guard_incident(failure: MoltFailure) -> bool:
    return (
        failure.guard_violation is not None
        or bool(failure.orphaned_process_groups)
        or failure.infrastructure_failure is not None
        or failure.status == "infrastructure_error"
    )


def _batch_build_suite_failure(
    failure: MoltFailure,
    custody: object,
    env: Mapping[str, str],
    *,
    response_received: bool = False,
) -> MoltFailure:
    if (
        not isinstance(custody, BatchCompileRequestCustody)
        or failure.timed_out
        or _failure_has_guard_incident(failure)
    ):
        return failure
    sources = (custody.suite_trip_evidence, harness_outcomes.read_suite_trip(env))
    request_finished_at_ns = custody.request_finished_at_ns
    matches = harness_outcomes.matching_suite_trips(
        custody.child_process,
        custody.owned_process_identities,
        request_started_at_ns=custody.request_started_at_ns,
        evidence=sources,
        request_finished_at_ns=request_finished_at_ns,
    )
    if matches:
        trip, path = min(
            matches, key=lambda item: item[0].termination_claimed_at_ns or 0
        )
        refs = failure.log_refs
        if path is not None:
            refs = (*refs, {"kind": "suite_rss_trip", "path": str(path)})
        return replace(
            failure,
            status="rss_limit_exceeded",
            returncode=memory_guard.GUARD_RETURN_CODE,
            guard_violation=trip.violation.as_payload(),
            log_refs=refs,
        )
    daemon_response = response_received and _failure_is_backend_daemon_transport(
        failure
    )
    for source in sources:
        if source is None:
            continue
        infrastructure = source.infrastructure_failure
        if (
            infrastructure is None
            and daemon_response
            and any(
                trip.attempted_between(
                    custody.request_started_at_ns, request_finished_at_ns
                )
                for trip in source.trips
            )
        ):
            # An adopted daemon can outlive or be shared by batch requests.
            # A concurrent suite incident warrants refusal, but its victim is
            # insufficient to claim this request exceeded its RSS limit.
            infrastructure = memory_guard.GuardInfrastructureFailure(
                phase="rss_trip_evidence",
                details=(
                    "Suite RSS termination was attempted during the batch request. "
                    "The failed backend daemon could not be bound to the recorded victim.",
                ),
            )
        if infrastructure is None:
            continue
        refs = failure.log_refs
        if source.path is not None:
            refs = (*refs, {"kind": "suite_rss_trip", "path": str(source.path)})
        return replace(
            failure,
            status="infrastructure_error",
            returncode=memory_guard.INFRASTRUCTURE_RETURN_CODE,
            infrastructure_failure=infrastructure,
            log_refs=refs,
        )
    return failure


def molt_failure_payload(failure: MoltFailure) -> dict[str, object]:
    return {
        "phase": failure.phase,
        "status": failure.status,
        "detail": failure.detail,
        "message": failure.message,
        "stdout_tail": _bounded_failure_text(failure.stdout),
        "stderr_tail": _bounded_failure_text(failure.stderr),
        "stdout_identity": (
            asdict(failure.stdout_identity)
            if failure.stdout_identity is not None
            else None
        ),
        "stderr_identity": (
            asdict(failure.stderr_identity)
            if failure.stderr_identity is not None
            else None
        ),
        "returncode": failure.returncode,
        "child_returncode": failure.child_returncode,
        "infrastructure_failure": memory_guard.infrastructure_failure_payload(
            failure.infrastructure_failure
        ),
        "timed_out": failure.timed_out,
        "elapsed_s": failure.elapsed_s,
        "signal": failure.signal,
        "guard_violation": failure.guard_violation,
        "orphaned_process_groups": list(failure.orphaned_process_groups),
        "log_refs": list(failure.log_refs),
    }


def _molt_failure_json_fields(failure: MoltFailure | None) -> dict[str, object]:
    status = "pass" if failure is None else failure.status
    payload = None if failure is None else molt_failure_payload(failure)
    return {
        "molt_status": status,
        "molt_run_status": status,
        "molt_run_returncode": 0 if failure is None else failure.returncode,
        "molt_run_timed_out": False if failure is None else failure.timed_out,
        "molt_failure": payload,
        "molt_failure_phase": None if payload is None else payload["phase"],
        "molt_failure_status": None if payload is None else payload["status"],
        "molt_failure_detail": None if payload is None else payload["detail"],
        "molt_failure_message": None if payload is None else payload["message"],
        "molt_failure_returncode": None if payload is None else payload["returncode"],
        "molt_failure_child_returncode": (
            None if payload is None else payload["child_returncode"]
        ),
        "molt_failure_infrastructure_failure": (
            None if payload is None else payload["infrastructure_failure"]
        ),
        "molt_failure_timed_out": (False if payload is None else payload["timed_out"]),
        "molt_failure_elapsed_s": None if payload is None else payload["elapsed_s"],
        "molt_failure_signal": None if payload is None else payload["signal"],
        "molt_failure_guard_violation": (
            None if payload is None else payload["guard_violation"]
        ),
        "molt_failure_orphaned_process_groups": (
            [] if payload is None else payload["orphaned_process_groups"]
        ),
    }


def _emit_molt_build_failure(
    script: str, res: subprocess.CompletedProcess[str]
) -> None:
    print(
        f"Molt build failed for {Path(script).name} with exit {res.returncode}.",
        file=sys.stderr,
    )
    for label, text in (("stdout", res.stdout), ("stderr", res.stderr)):
        body = (text or "").strip()
        if not body:
            continue
        if len(body) > 4000:
            body = body[-4000:]
            body = f"... <truncated to last 4000 chars>\n{body}"
        print(f"--- Molt build {label} ---\n{body}", file=sys.stderr)


def _emit_molt_failure_summary(
    script: str,
    failure: MoltFailure,
    *,
    prefix: str = "Molt build failed",
) -> None:
    parts = [
        f"phase={failure.phase}",
        f"status={failure.status}",
    ]
    if failure.detail:
        parts.append(f"detail={failure.detail}")
    if failure.returncode is not None:
        parts.append(f"returncode={failure.returncode}")
    if failure.child_returncode is not None:
        parts.append(f"child_returncode={failure.child_returncode}")
    if failure.infrastructure_failure is not None:
        parts.append(f"infrastructure_phase={failure.infrastructure_failure.phase}")
    if failure.timed_out:
        parts.append("timed_out=true")
    if failure.elapsed_s is not None:
        parts.append(f"elapsed_s={failure.elapsed_s:.3f}")
    print(
        f"{prefix} for {Path(script).name}: " + " ".join(parts),
        file=sys.stderr,
    )
    message = _bounded_failure_text(failure.message)
    if message:
        print(f"--- Molt failure message ---\n{message}", file=sys.stderr)


def _failure_is_backend_daemon_transport(failure: MoltFailure) -> bool:
    return (
        failure.phase == "build"
        and failure.detail is not None
        and failure.detail.startswith("backend_daemon_")
    )


def _failure_should_retry_build(failure: MoltFailure) -> bool:
    return (
        not failure.timed_out
        and not _failure_has_guard_incident(failure)
        and failure.phase == "build"
        and failure.detail is not None
        and failure.detail.startswith(("backend_daemon_", "batch_server_"))
    )


def _restart_batch_server_for_retry(
    batch_server: _BenchBatchBuildServer | object | None,
    failure: MoltFailure,
    *,
    source_cwd: Path | None,
) -> None:
    if batch_server is None or not _failure_is_backend_daemon_transport(failure):
        return
    restart = getattr(batch_server, "restart", None)
    if not callable(restart):
        return
    try:
        restart(source_cwd=source_cwd)
    except Exception as restart_exc:  # noqa: BLE001
        print(
            "warning: failed to restart batch compile server after "
            f"{failure.detail or failure.status}: {restart_exc}",
            file=sys.stderr,
        )


def prepare_molt_binary(
    script: str,
    extra_args: list[str] | None = None,
    env: Mapping[str, str] | None = None,
    *,
    build_profile: str = "release",
    batch_server: _BenchBatchBuildServer | None = None,
    build_timeout_s: float = DEFAULT_BATCH_BUILD_TIMEOUT_S,
    limits: harness_memory_guard.HarnessMemoryLimits | None = None,
    use_molt_build_cache: bool = True,
    build_target: BenchBuildTarget = "native",
    source_cwd: Path | None = None,
) -> MoltBinary | MoltFailure:
    build_timeout_s = validate_build_timeout(build_timeout_s)
    _admit_build_target(build_target)
    env = _canonical_bench_env(env)
    source_cwd = _benchmark_project_root(source_cwd, env)
    env = ProcessEnvironment(env).updated({"MOLT_PROJECT_ROOT": str(source_cwd)})
    script_path = Path(script)
    script = str(script_path if script_path.is_absolute() else source_cwd / script_path)
    _prune_backend_daemons(env)
    resolved_limits = limits or harness_memory_guard.limits_from_env("MOLT_BENCH", env)
    bench_tmp_root = _bench_tmp_root(env)

    def _attempt_build() -> MoltBinary | MoltFailure:
        temp_dir = _new_bench_temp(bench_tmp_root, env)
        transferred = False
        primary: BaseException | None = None
        failure: MoltFailure | None = None
        try:
            out_dir = Path(temp_dir.name)
            admission_start = time.perf_counter()
            try:
                params = _molt_build_params(
                    script=script,
                    out_dir=out_dir,
                    build_profile=build_profile,
                    extra_args=extra_args,
                    env=env,
                    use_molt_build_cache=use_molt_build_cache,
                    build_target=build_target,
                    source_cwd=source_cwd,
                )
            except (AttributeError, TypeError, ValueError) as exc:
                primary = exc
                failure = _classified_molt_failure(
                    phase="build",
                    returncode=2,
                    stderr=str(exc),
                    elapsed_s=time.perf_counter() - admission_start,
                    default_status="build_failed",
                    detail="build_request_invalid",
                )
                _emit_molt_failure_summary(script, failure)
                return failure
            args = [
                sys.executable,
                "-m",
                "molt.cli",
                "build",
                *_molt_build_arguments(
                    script=script,
                    out_dir=out_dir,
                    build_profile=build_profile,
                    extra_args=extra_args,
                    use_molt_build_cache=use_molt_build_cache,
                    build_target=build_target,
                ),
            ]
            start = time.perf_counter()
            custody = None
            try:
                if batch_server is None:
                    res = harness_memory_guard.guarded_completed_process(
                        args,
                        prefix="MOLT_BENCH",
                        env=env,
                        cwd=source_cwd,
                        capture_output=True,
                        text=True,
                        timeout=build_timeout_s,
                        limits=resolved_limits,
                    )
                else:
                    response = batch_server.request_build(
                        params,
                        env_overrides=env,
                        timeout_s=build_timeout_s,
                        source_cwd=source_cwd,
                    )
                    if isinstance(response, BatchCompileResponse):
                        custody = response.custody
                    res = _batch_response_completed_process(args, response)
            except (
                RuntimeError,
                TimeoutError,
                ValueError,
                subprocess.TimeoutExpired,
            ) as exc:
                primary = exc
                failure = _classified_molt_exception(
                    phase="build",
                    exc=exc,
                    elapsed_s=time.perf_counter() - start,
                    default_status="build_failed",
                )
                failure = _batch_build_suite_failure(
                    failure, getattr(exc, "batch_request_custody", None), env
                )
                if (
                    batch_server is not None
                    and not _failure_has_guard_incident(failure)
                    and _batch_server_stream_failure(exc)
                ):
                    try:
                        batch_server.restart(source_cwd=source_cwd)
                    except Exception as restart_exc:
                        print(
                            "warning: failed to restart batch compile server after "
                            f"protocol failure: {restart_exc}",
                            file=sys.stderr,
                        )
                _emit_molt_failure_summary(script, failure)
                return failure
            build_s = time.perf_counter() - start

            if res.returncode != 0:
                _emit_molt_build_failure(script, res)
                failure = _classified_molt_completed_failure(
                    res,
                    phase="build",
                    elapsed_s=build_s,
                    default_status="build_failed",
                )
                failure = _batch_build_suite_failure(
                    failure, custody, env, response_received=True
                )
                _emit_molt_failure_summary(script, failure)
                return failure

            try:
                payload = json.loads(res.stdout.strip() or "{}")
                if not isinstance(payload, dict) or not isinstance(
                    payload.get("data", {}), dict
                ):
                    raise ValueError("build JSON must contain an object result")
            except (json.JSONDecodeError, ValueError) as exc:
                primary = exc
                _emit_molt_build_failure(script, res)
                failure = _classified_molt_failure(
                    phase="build",
                    returncode=res.returncode,
                    stdout=res.stdout,
                    stderr=res.stderr,
                    elapsed_s=build_s,
                    default_status="build_output_invalid",
                    detail="build_json_invalid",
                )
                _emit_molt_failure_summary(script, failure)
                return failure

            manifest_path = None
            if build_target == "wasm":
                try:
                    output_path, manifest_path = _resolve_wasm_benchmark_output(payload)
                except (OSError, ValueError, TypeError) as exc:
                    primary = exc
                    failure = _classified_molt_failure(
                        phase="build",
                        returncode=res.returncode,
                        stdout=res.stdout,
                        stderr=str(exc),
                        elapsed_s=build_s,
                        default_status="build_artifact_missing",
                        detail="wasm_linked_manifest_invalid",
                    )
                    _emit_molt_failure_summary(script, failure)
                    return failure
            else:
                output_path = _resolve_molt_output(payload)
            if output_path is None:
                failure = _classified_molt_failure(
                    phase="build",
                    returncode=res.returncode,
                    stdout=res.stdout,
                    stderr=res.stderr,
                    elapsed_s=build_s,
                    default_status="build_artifact_missing",
                    detail="build_output_missing",
                )
                _emit_molt_failure_summary(script, failure)
                return failure

            binary_size = output_path.stat().st_size / 1024
            guest_stderr_path = None
            if manifest_path is not None:
                guest_stderr_path = out_dir / "guest-stderr.bin"
                with guest_stderr_path.open("xb"):
                    pass
            binary = MoltBinary(
                output_path,
                temp_dir,
                build_s,
                binary_size,
                payload.get("data", {}).get("observed_toolchain"),
                manifest_path,
                guest_stderr_path,
            )

            transferred = True
            return binary
        except BaseException as exc:
            primary = exc
            raise
        finally:
            if not transferred:
                try:
                    _cleanup_bench_temp(temp_dir, primary)
                except BaseException as exc:
                    if failure is not None:
                        exc.benchmark_build_failure = failure
                        exc.add_note(
                            f"benchmark build failed before cleanup: {failure.status}"
                        )
                    raise

    result = _attempt_build()
    if isinstance(result, MoltBinary):
        return result

    # Repair transport/daemon state only when the first build had no timeout
    # or guard failure. A cleanup restart does not renew a spent build budget.
    if not _failure_should_retry_build(result):
        return result

    _restart_batch_server_for_retry(batch_server, result, source_cwd=source_cwd)
    print(
        "Backend build failed "
        f"(status={result.status}"
        f"{f' detail={result.detail}' if result.detail else ''}); "
        "pruning stale daemons and retrying...",
        file=sys.stderr,
    )
    _prune_backend_daemons(env)
    time.sleep(1)
    return _attempt_build()


def measure_molt_run(
    binary: Path,
    env: Mapping[str, str] | None = None,
    label: str | None = None,
    run_args: list[str] | None = None,
    timeout_s: float | None = None,
    limits: harness_memory_guard.HarnessMemoryLimits | None = None,
    cwd: Path | None = None,
) -> RunSample | MoltFailure:
    cmd = [str(binary)]
    if run_args:
        cmd.extend(run_args)
    return _measure_runtime_command(
        cmd, env=env, label=label, timeout_s=timeout_s, limits=limits, cwd=cwd
    )


def _measure_runtime_command(
    cmd: list[str],
    *,
    env: Mapping[str, str] | None,
    label: str | None,
    timeout_s: float | None,
    limits: harness_memory_guard.HarnessMemoryLimits | None,
    cwd: Path | None,
) -> RunSample | MoltFailure:
    """Preserve complete execution or failure evidence for every runtime."""
    start = time.perf_counter()
    try:
        res = harness_memory_guard.guarded_completed_process(
            cmd,
            prefix="MOLT_BENCH",
            capture_output=True,
            text=False,
            encoding="utf-8",
            errors="surrogateescape",
            env=env,
            cwd=cwd,
            timeout=timeout_s,
            limits=limits,
        )
    except subprocess.TimeoutExpired as exc:
        failure = _classified_molt_exception(
            phase="run",
            exc=exc,
            elapsed_s=time.perf_counter() - start,
            default_status="runtime_failed",
        )
        _emit_molt_failure_summary(
            label or cmd[0],
            failure,
            prefix=(
                "Benchmark run timed out"
                if failure.status == "timeout"
                else "Benchmark run failed"
            ),
        )
        return failure
    observed = observed_run_outcome(
        res, captured_stderr=res.child_stderr, require_peak_rss=False
    )
    if not observed.ok:
        failure = _classified_molt_failure(
            phase="run",
            returncode=res.returncode,
            stdout=observed.stdout,
            stderr=observed.stderr,
            stdout_identity=observed.stdout_identity,
            stderr_identity=observed.stderr_identity,
            timed_out=res.timed_out,
            elapsed_s=observed.elapsed_s,
            violation=res.violation,
            child_returncode=res.child_returncode,
            infrastructure_failure=res.infrastructure_failure,
            orphaned_process_groups=tuple(res.orphaned_process_groups),
            default_status="runtime_failed",
        )
        if observed.status == "infrastructure_error":
            failure = replace(
                failure,
                phase="run",
                status="infrastructure_error",
                signal=None,
                detail=failure.detail or "guard_execution_incomplete",
            )
        elif observed.status == "error":
            failure = replace(
                failure,
                detail="measurement_evidence_missing",
                message="missing direct-child execution clock or captured-output evidence",
            )
        _emit_molt_failure_summary(
            label or cmd[0], failure, prefix="Benchmark run failed"
        )
        return failure
    assert observed.elapsed_s is not None
    assert observed.stdout is not None and observed.stderr is not None
    return RunSample(observed.elapsed_s, observed.stdout, observed.stderr)


def collect_samples(
    measure_fn: Callable[[], RunSample | MoltFailure],
    samples: int,
    warmup: int = 0,
    *,
    validate_inputs: Callable[[], None] | None = None,
    validate_output: Callable[[RunSample], MoltFailure | None] | None = None,
) -> SampleBatch:
    # Warmup runs are discarded. They prime (1) the page cache for the binary
    # and its shared libs, and (2) on macOS the amfid/provenance cache for the
    # binary's cdhash — both keyed to the EXACT artifact path the measured runs
    # reuse, so the recorded samples reflect warm steady-state. The same warmup
    # count is applied identically to every runtime (cpython, pypy, molt) by the
    # shared call site in `_bench_one`, keeping the comparison fair. Cold-start
    # and binary-size live in tools/output_startup_size_audit.py, not here.
    warmup_samples: list[RunSample] = []
    measured: list[RunSample] = []
    for batch, count in ((warmup_samples, warmup), (measured, samples)):
        for _ in range(count):
            if validate_inputs is not None:
                validate_inputs()
            sample = measure_fn()
            if validate_inputs is not None:
                validate_inputs()
            if isinstance(sample, MoltFailure):
                return SampleBatch(measured, False, warmup_samples, sample)
            if not isinstance(sample, RunSample):
                raise TypeError(
                    "runtime measurement requires a typed sample or failure"
                )
            if validate_output is not None:
                failure = validate_output(sample)
                if failure is not None:
                    return SampleBatch(measured, False, warmup_samples, failure)
            batch.append(sample)
    return SampleBatch(measured, bool(measured), warmup_samples)


def summarize_samples(samples: list[float]) -> dict[str, float | list[float]]:
    mean = statistics.mean(samples)
    median = statistics.median(samples)
    variance = statistics.pvariance(samples) if len(samples) > 1 else 0.0
    min_s = min(samples)
    max_s = max(samples)
    return {
        "mean_s": mean,
        "median_s": median,
        "variance_s": variance,
        "range_s": max_s - min_s,
        "min_s": min_s,
        "max_s": max_s,
        "samples_s": list(samples),
    }


def _sha256_text(text: str) -> str:
    return hashlib.sha256(text.encode("utf-8", "surrogatepass")).hexdigest()


def _stable_output(batch: SampleBatch) -> tuple[str, str] | None:
    if not batch.ok or not batch.samples:
        return None
    first = batch.samples[0]
    expected = (first.stdout, first.stderr)
    if all(
        (sample.stdout, sample.stderr) == expected
        for sample in (*batch.warmup_samples, *batch.samples)
    ):
        return expected
    return None


def _output_parity_evidence(
    reference_batch: SampleBatch | None,
    molt_batch: SampleBatch,
    *,
    reference_runtime: str,
    reference_required: bool,
    reference_reason: str,
) -> dict[str, object]:
    empty_hashes = {
        "reference_stdout_sha256": None,
        "molt_stdout_sha256": None,
        "reference_stderr_sha256": None,
        "molt_stderr_sha256": None,
    }
    if not reference_required:
        return {
            "checked": False,
            "ok": None,
            "reference_runtime": reference_runtime,
            "reason": reference_reason,
            "stdout_match": None,
            "stderr_match": None,
            **empty_hashes,
        }

    if reference_batch is None or not reference_batch.ok:
        failure = reference_batch.failure if reference_batch is not None else None
        mismatch = (
            failure is not None and failure.detail == "sealed_reference_oracle_mismatch"
        )
        return {
            "checked": mismatch,
            "ok": False if mismatch else None,
            "reference_runtime": reference_runtime,
            "reason": "reference_oracle_mismatch"
            if mismatch
            else "reference_unavailable",
            "stdout_match": None,
            "stderr_match": None,
            **empty_hashes,
        }

    reference_output = _stable_output(reference_batch)
    if reference_output is None:
        return {
            "checked": True,
            "ok": False,
            "reference_runtime": reference_runtime,
            "reason": "reference_unstable",
            "stdout_match": None,
            "stderr_match": None,
            **empty_hashes,
        }

    if not molt_batch.ok:
        reference_stdout, reference_stderr = reference_output
        return {
            "checked": True,
            "ok": False,
            "reference_runtime": reference_runtime,
            "reason": "molt_unavailable",
            "stdout_match": None,
            "stderr_match": None,
            "reference_stdout_sha256": _sha256_text(reference_stdout),
            "molt_stdout_sha256": None,
            "reference_stderr_sha256": _sha256_text(reference_stderr),
            "molt_stderr_sha256": None,
        }

    molt_output = _stable_output(molt_batch)
    if molt_output is None:
        reference_stdout, reference_stderr = reference_output
        return {
            "checked": True,
            "ok": False,
            "reference_runtime": reference_runtime,
            "reason": "molt_unstable",
            "stdout_match": None,
            "stderr_match": None,
            "reference_stdout_sha256": _sha256_text(reference_stdout),
            "molt_stdout_sha256": None,
            "reference_stderr_sha256": _sha256_text(reference_stderr),
            "molt_stderr_sha256": None,
        }

    reference_stdout, reference_stderr = reference_output
    molt_stdout, molt_stderr = molt_output
    stdout_match = reference_stdout == molt_stdout
    stderr_match = reference_stderr == molt_stderr
    ok = stdout_match and stderr_match
    if ok:
        reason = "match"
    elif not stdout_match:
        reason = "stdout_mismatch"
    else:
        reason = "stderr_mismatch"
    return {
        "checked": True,
        "ok": ok,
        "reference_runtime": reference_runtime,
        "reason": reason,
        "stdout_match": stdout_match,
        "stderr_match": stderr_match,
        "reference_stdout_sha256": _sha256_text(reference_stdout),
        "molt_stdout_sha256": _sha256_text(molt_stdout),
        "reference_stderr_sha256": _sha256_text(reference_stderr),
        "molt_stderr_sha256": _sha256_text(molt_stderr),
    }


def _has_native_output_parity_failures(payload: dict) -> bool:
    for stats in payload.get("benchmarks", {}).values():
        parity = stats.get("molt_output_parity")
        if (
            isinstance(parity, dict)
            and parity.get("checked")
            and parity.get("ok") is False
        ):
            return True
    return False


def _module_available(name: str) -> bool:
    return importlib.util.find_spec(name) is not None


def _find_compiled_binary(output_dir: Path, stem: str) -> Path | None:
    candidates = [
        output_dir / stem,
        output_dir / f"{stem}.bin",
        output_dir / f"{stem}.exe",
    ]
    for candidate in candidates:
        if candidate.is_file():
            return candidate
    for candidate in sorted(output_dir.glob(f"{stem}*")):
        if candidate.is_file() and os.access(candidate, os.X_OK):
            return candidate
    return None


def _nuitka_command(explicit_cmd: str | None) -> list[str] | None:
    if explicit_cmd:
        parts = shlex.split(explicit_cmd)
        return parts if parts else None
    nuitka = shutil.which("nuitka")
    if nuitka:
        return [nuitka]
    if _module_available("nuitka"):
        return [sys.executable, "-m", "nuitka"]
    return None


def _prepare_nuitka_runner(
    script_path: Path,
    build_root: Path,
    base_env: Mapping[str, str],
    *,
    tty: bool,
    nuitka_cmd: list[str] | None,
    limits: harness_memory_guard.HarnessMemoryLimits,
) -> BenchRunner | None:
    if nuitka_cmd is None:
        return None
    build_root = _admit_bench_output(
        build_root, base_env, option="Nuitka build directory"
    )
    # Nuitka derives build/dist/onefile paths itself. An exclusively created
    # scratch directory prevents reuse of pre-existing nested output symlinks.
    temp_dir = _new_bench_temp(build_root, base_env)
    transferred = False
    primary: BaseException | None = None
    try:
        module_dir = Path(temp_dir.name)
        build_start = time.perf_counter()
        build = _run_cmd(
            [
                *nuitka_cmd,
                "--onefile",
                "--output-dir",
                str(module_dir),
                "--remove-output",
                str(script_path),
            ],
            env=base_env,
            capture=not tty,
            tty=tty,
            limits=limits,
        )
        build_s = time.perf_counter() - build_start
        if build.returncode != 0:
            return None
        binary_path = _find_compiled_binary(module_dir, script_path.stem)
        if binary_path is None:
            return None
        size_kb = binary_path.stat().st_size / 1024
        runner = BenchRunner(
            [str(binary_path)],
            None,
            base_env,
            temp_dir,
            build_s=build_s,
            size_kb=size_kb,
        )

        transferred = True
        return runner
    except BaseException as exc:
        primary = exc
        raise
    finally:
        if not transferred:
            _cleanup_bench_temp(temp_dir, primary)


def _pyodide_command(explicit_cmd: str | None) -> list[str] | None:
    if explicit_cmd:
        parts = shlex.split(explicit_cmd)
        return parts if parts else None
    env_cmd = os.environ.get("MOLT_BENCH_PYODIDE_CMD", "").strip()
    if env_cmd:
        parts = shlex.split(env_cmd)
        return parts if parts else None
    return None


def _prepare_pyodide_runner(
    script_path: Path,
    base_env: Mapping[str, str],
    *,
    pyodide_cmd: list[str] | None,
) -> BenchRunner | None:
    if pyodide_cmd is None:
        return None
    return BenchRunner(pyodide_cmd, str(script_path), base_env, None)


def _prepare_codon_runner(
    script_path: Path,
    build_root: Path,
    base_env: Mapping[str, str],
    *,
    tty: bool,
    limits: harness_memory_guard.HarnessMemoryLimits,
) -> BenchRunner | None:
    codon = shutil.which("codon")
    if not codon:
        return None
    arch_prefix: list[str] = []
    if platform.system() == "Darwin" and platform.machine() == "x86_64":
        arch_prefix = ["/usr/bin/arch", "-arm64"]
    module_name = f"bench_codon_{script_path.stem}"
    build_root = _admit_bench_output(
        build_root, base_env, option="Codon build directory"
    )
    temp_dir = _new_bench_temp(build_root, base_env)
    transferred = False
    primary: BaseException | None = None
    try:
        module_dir = Path(temp_dir.name)
        binary_path = module_dir / module_name
        env = ProcessEnvironmentBuilder(base_env)
        codon_home: str | None = None
        if "CODON_HOME" not in env:
            codon_path = Path(codon).resolve()
            candidate = codon_path.parent.parent
            if (candidate / "lib" / "codon").exists():
                codon_home = str(candidate)
                env["CODON_HOME"] = codon_home
        else:
            codon_home = env.get("CODON_HOME")
        env = ProcessEnvironment(env)
        build_start = time.perf_counter()
        build = _run_cmd(
            arch_prefix
            + [codon, "build", "-release", str(script_path), "-o", str(binary_path)],
            env=env,
            capture=not tty,
            tty=tty,
            limits=limits,
        )
        build_s = time.perf_counter() - build_start
        if build.returncode != 0:
            return None
        if codon_home:
            libomp = Path(codon_home) / "lib" / "codon" / "libomp.dylib"
            target = module_dir / "libomp.dylib"
            if libomp.exists() and not target.exists():
                target = _admit_bench_output(
                    target, base_env, option="Codon library copy"
                )
                shutil.copy2(libomp, target)
        if not binary_path.is_file():
            return None
        size_kb = binary_path.stat().st_size / 1024
        runner = BenchRunner(
            arch_prefix + [str(binary_path)],
            None,
            env,
            temp_dir,
            build_s=build_s,
            size_kb=size_kb,
        )

        transferred = True
        return runner
    except BaseException as exc:
        primary = exc
        raise
    finally:
        if not transferred:
            _cleanup_bench_temp(temp_dir, primary)


def _pypy_command(
    env: Mapping[str, str], limits: harness_memory_guard.HarnessMemoryLimits
) -> list[str] | None:
    if not shutil.which("uv"):
        print("Skipping PyPy: uv not found.", file=sys.stderr)
        return None
    probe = harness_memory_guard.guarded_completed_process(
        [
            "uv",
            "run",
            "--no-project",
            "--python",
            "pypy@3.11",
            "python",
            "-c",
            "print('ok')",
        ],
        prefix="MOLT_BENCH",
        env=env,
        capture_output=True,
        text=True,
        limits=limits,
    )
    if probe.returncode != 0:
        msg = (probe.stderr or probe.stdout).strip().splitlines()
        hint = msg[-1] if msg else "PyPy unavailable for this Python requirement"
        print(f"Skipping PyPy: {hint}", file=sys.stderr)
        return None
    return ["uv", "run", "--no-project", "--python", "pypy@3.11", "python"]


def bench_results(
    benchmarks,
    samples,
    warmup,
    use_cpython,
    use_pypy,
    use_codon,
    use_nuitka,
    use_pyodide,
    super_run,
    runtime_timeout_s,
    molt_build_profile,
    *,
    workloads: Mapping[str, AdmittedBenchmarkWorkload],
    tty: bool,
    nuitka_cmd: str | None,
    pyodide_cmd: str | None,
    use_molt_build_cache: bool = True,
    artifact_root: Path | None = None,
    cpython: PythonInterpreter | None = None,
):
    base_env = _base_python_env()
    if artifact_root is not None:
        _admit_bench_guard_artifacts(artifact_root, base_env)
    base_env = ProcessEnvironmentBuilder(_canonical_bench_env(base_env))
    bench_tmp_root = _bench_tmp_root(base_env)
    sentinel_artifact_root = _admit_bench_output(
        artifact_root if artifact_root is not None else bench_tmp_root,
        base_env,
        option="artifact_root",
    )
    _admit_bench_guard_artifacts(sentinel_artifact_root, base_env)
    base_env = ProcessEnvironment(base_env)
    limits = harness_memory_guard.limits_from_env("MOLT_BENCH", base_env)
    runtimes = {}
    if use_cpython:
        cpython = cpython or _select_cpython_reference()
        runtimes["cpython"] = list(cpython.command)
    if use_pypy:
        pypy_cmd = _pypy_command(base_env, limits)
        if pypy_cmd:
            runtimes["pypy"] = pypy_cmd

    if use_codon and not shutil.which("codon"):
        print("Skipping Codon: codon not found.", file=sys.stderr)
        use_codon = False
    resolved_nuitka_cmd = _nuitka_command(nuitka_cmd) if use_nuitka else None
    if use_nuitka and resolved_nuitka_cmd is None:
        print(
            "Skipping Nuitka: nuitka not found (or pass --nuitka-cmd).",
            file=sys.stderr,
        )
        use_nuitka = False
    resolved_pyodide_cmd = _pyodide_command(pyodide_cmd) if use_pyodide else None
    if use_pyodide and resolved_pyodide_cmd is None:
        print(
            "Skipping Pyodide: set --pyodide-cmd or MOLT_BENCH_PYODIDE_CMD.",
            file=sys.stderr,
        )
        use_pyodide = False

    header = (
        f"{'Benchmark':<30} | {'CPython(s)':<10} | {'PyPy(s)':<10} | "
        f"{'CodonBuild':<10} | {'CodonRun':<10} | {'NuitkaBld':<10} | "
        f"{'NuitkaRun':<10} | {'PyodideRun':<10} | {'MoltBuild':<10} | "
        f"{'MoltRun':<10} | {'MoltKB':<10} | {'Speedup':<10} | {'M/PyPy':<10} | "
        f"{'M/Codon':<10} | {'M/Nuitka':<10} | {'M/Pyodide':<10}"
    )
    print(header)
    print("-" * len(header))

    codon_root = bench_tmp_root / "codon"
    nuitka_root = bench_tmp_root / "nuitka"

    data = {}
    with harness_memory_guard.repo_process_sentinel(
        repo_root=REPO_ROOT,
        artifact_root=sentinel_artifact_root,
        label="bench",
        limits=limits,
    ) as sentinel:
        batch_server = _BenchBatchBuildServer(base_env, borrowed_sentinel=sentinel)
        try:
            for script in benchmarks:
                data.update(
                    _bench_one(
                        script,
                        samples,
                        warmup,
                        runtimes,
                        use_codon,
                        use_nuitka,
                        use_pyodide,
                        super_run,
                        runtime_timeout_s,
                        molt_build_profile,
                        workload=workloads[script],
                        tty=tty,
                        base_env=base_env,
                        codon_root=codon_root,
                        nuitka_root=nuitka_root,
                        resolved_nuitka_cmd=resolved_nuitka_cmd,
                        resolved_pyodide_cmd=resolved_pyodide_cmd,
                        batch_server=batch_server,
                        limits=limits,
                        use_molt_build_cache=use_molt_build_cache,
                    )
                )
        finally:
            batch_server.close()

    if use_cpython and cpython is not None:
        from molt.python_interpreter import benchmark_python_metadata

        metadata = benchmark_python_metadata(cpython)
        for entry in data.values():
            entry["cpython_oracle"] = metadata
    return data


def _bench_one(
    script,
    samples,
    warmup,
    runtimes,
    use_codon,
    use_nuitka,
    use_pyodide,
    super_run,
    runtime_timeout_s,
    molt_build_profile,
    *,
    workload: AdmittedBenchmarkWorkload,
    tty: bool,
    base_env: Mapping[str, str],
    codon_root: Path,
    nuitka_root: Path,
    resolved_nuitka_cmd: list[str] | None,
    resolved_pyodide_cmd: list[str] | None,
    batch_server: _BenchBatchBuildServer,
    limits: harness_memory_guard.HarnessMemoryLimits,
    use_molt_build_cache: bool = True,
):
    results = {}
    runtime_ok = {}
    runtime_batches: dict[str, SampleBatch] = {}
    stats = {}
    data = {}
    if Path(script).expanduser().absolute() != workload.script:
        raise ValueError("benchmark source differs from admitted workload")
    workload.verify()
    name = workload.record["entry"]
    reference_contract = benchmark_reference_contract(script)
    run_args = workload.record["run_args"]
    sealed = workload.record["sealed_inputs"] is not None
    cpython_only = sealed or "reference_wheel" in workload.record
    if sealed and "cpython" not in runtimes:
        raise ValueError(
            "sealed application measurement requires a qualified CPython reference"
        )

    def validate_reference_output(sample: RunSample) -> MoltFailure | None:
        try:
            workload.verify_reference_output(sample.stdout, sample.stderr)
        except BenchmarkOracleMismatch as exc:
            return MoltFailure(
                phase="reference",
                status="output_mismatch",
                returncode=0,
                timed_out=False,
                elapsed_s=sample.elapsed_s,
                detail="sealed_reference_oracle_mismatch",
                message=str(exc),
                stdout=sample.stdout,
                stderr=sample.stderr,
                child_returncode=0,
            )
        return None

    for rt_name, cmd in runtimes.items():
        if not reference_contract.external_baselines:
            continue
        if cpython_only and rt_name != "cpython":
            print(
                f"Skipping {rt_name} for {name}: reference admission is CPython-only.",
                file=sys.stderr,
            )
            continue
        reference = workload.reference_invocation(
            cmd, base_env, isolated=rt_name == "cpython"
        )
        batch = collect_samples(
            lambda: measure_runtime(
                list(reference.command),
                env=reference.environment,
                cwd=reference.cwd,
                timeout_s=runtime_timeout_s,
                label=f"{name} [{rt_name}]",
                limits=limits,
            ),
            samples,
            warmup=warmup,
            validate_inputs=workload.verify,
            validate_output=validate_reference_output
            if sealed and rt_name == "cpython"
            else None,
        )
        runtime_batches[rt_name] = batch
        sample_times = batch.times_s
        results[rt_name] = statistics.mean(sample_times) if batch.ok else None
        runtime_ok[rt_name] = batch.ok
        if batch.ok:
            # Always record min (best-achievable, hyperfine norm) and σ
            # (via variance_s) alongside the mean headline so best-case
            # regressions are caught without requiring --super-run.
            stats[rt_name] = summarize_samples(sample_times)

    codon_time: float | None = None
    codon_build: float | None = None
    codon_size: float | None = None
    codon_ok = False
    codon_batch: SampleBatch | None = None
    if use_codon and reference_contract.external_baselines and not cpython_only:
        workload.verify()
        runner = _prepare_codon_runner(
            Path(script),
            codon_root,
            base_env,
            tty=tty,
            limits=limits,
        )
        if runner is not None:
            primary = None
            try:
                codon_build = runner.build_s
                codon_size = runner.size_kb
                codon_batch = collect_samples(
                    lambda: measure_runtime(
                        runner.cmd,
                        runner.script,
                        env=runner.env,
                        run_args=run_args,
                        timeout_s=runtime_timeout_s,
                        label=f"{name} [codon]",
                        limits=limits,
                    ),
                    samples,
                    warmup=warmup,
                    validate_inputs=workload.verify,
                )
                codon_ok = codon_batch.ok
                if codon_ok:
                    codon_samples = codon_batch.times_s
                    codon_time = statistics.mean(codon_samples)
                    # min + σ recorded unconditionally (hyperfine norm), matching
                    # the primary-runtime lane so best-case regressions are visible
                    # without --super-run.
                    stats["codon"] = summarize_samples(codon_samples)
            except BaseException as exc:
                primary = exc
                raise
            finally:
                assert runner.temp_dir is not None
                _cleanup_bench_temp(runner.temp_dir, primary)
        else:
            print(f"Skipping Codon for {name}.", file=sys.stderr)

    nuitka_time: float | None = None
    nuitka_build: float | None = None
    nuitka_size: float | None = None
    nuitka_ok = False
    nuitka_batch: SampleBatch | None = None
    if use_nuitka and reference_contract.external_baselines and not cpython_only:
        workload.verify()
        runner = _prepare_nuitka_runner(
            Path(script),
            nuitka_root,
            base_env,
            tty=tty,
            nuitka_cmd=resolved_nuitka_cmd,
            limits=limits,
        )
        if runner is not None:
            primary = None
            try:
                nuitka_build = runner.build_s
                nuitka_size = runner.size_kb
                nuitka_batch = collect_samples(
                    lambda: measure_runtime(
                        runner.cmd,
                        runner.script,
                        env=runner.env,
                        run_args=run_args,
                        timeout_s=runtime_timeout_s,
                        label=f"{name} [nuitka]",
                        limits=limits,
                    ),
                    samples,
                    warmup=warmup,
                    validate_inputs=workload.verify,
                )
                nuitka_ok = nuitka_batch.ok
                if nuitka_ok:
                    nuitka_samples = nuitka_batch.times_s
                    nuitka_time = statistics.mean(nuitka_samples)
                    stats["nuitka"] = summarize_samples(nuitka_samples)
            except BaseException as exc:
                primary = exc
                raise
            finally:
                assert runner.temp_dir is not None
                _cleanup_bench_temp(runner.temp_dir, primary)
        else:
            print(f"Skipping Nuitka for {name}.", file=sys.stderr)

    pyodide_time: float | None = None
    pyodide_build: float | None = None
    pyodide_size: float | None = None
    pyodide_ok = False
    pyodide_batch: SampleBatch | None = None
    if use_pyodide and reference_contract.external_baselines and not cpython_only:
        workload.verify()
        runner = _prepare_pyodide_runner(
            Path(script), base_env, pyodide_cmd=resolved_pyodide_cmd
        )
        if runner is not None:
            pyodide_batch = collect_samples(
                lambda: measure_runtime(
                    runner.cmd,
                    runner.script,
                    env=runner.env,
                    run_args=run_args,
                    timeout_s=runtime_timeout_s,
                    label=f"{name} [pyodide]",
                    limits=limits,
                ),
                samples,
                warmup=warmup,
                validate_inputs=workload.verify,
            )
            pyodide_ok = pyodide_batch.ok
            if pyodide_ok:
                pyodide_samples = pyodide_batch.times_s
                pyodide_time = statistics.mean(pyodide_samples)
                stats["pyodide"] = summarize_samples(pyodide_samples)
        else:
            print(f"Skipping Pyodide for {name}.", file=sys.stderr)

    molt_time: float | None = None
    molt_size: float | None = None
    molt_build: float | None = None
    molt_args = workload.record["molt_args"]
    molt_ok = False
    molt_batch = SampleBatch([], False)
    molt_failure: MoltFailure | None = None
    build_observation: dict[str, Any] | None = None
    workload.verify()
    if sealed and not runtime_ok.get("cpython", False):
        reference_batch = runtime_batches.get("cpython")
        reference_failure = (
            reference_batch.failure if reference_batch is not None else None
        )
        molt_runner_result = (
            replace(reference_failure, phase="reference")
            if reference_failure is not None
            else MoltFailure(
                phase="reference",
                status="reference_unavailable",
                returncode=None,
                timed_out=False,
                elapsed_s=None,
                detail="sealed_reference_not_qualified",
                message="Sealed application has no successful oracle-qualified CPython reference",
            )
        )
    else:
        molt_runner_result = prepare_molt_binary(
            str(workload.execution_script),
            molt_args,
            env=workload.compiler_environment(base_env),
            build_profile=molt_build_profile,
            batch_server=batch_server,
            limits=limits,
            use_molt_build_cache=use_molt_build_cache,
            source_cwd=workload.source_cwd,
        )
    if isinstance(molt_runner_result, MoltBinary):
        molt_runner = molt_runner_result
        build_observation = molt_runner.build_observation
        primary = None
        try:
            guest = workload.guest_invocation([str(molt_runner.path)], base_env)
            molt_batch = collect_samples(
                lambda: measure_molt_run(
                    molt_runner.path,
                    env=guest.environment,
                    cwd=guest.cwd,
                    label=name,
                    run_args=list(guest.command[1:]),
                    timeout_s=runtime_timeout_s,
                    limits=limits,
                ),
                samples,
                warmup=warmup,
                validate_inputs=workload.verify,
            )
            molt_ok = molt_batch.ok
            molt_failure = molt_batch.failure
            if molt_ok and not reference_contract.external_baselines:
                output = _stable_output(molt_batch)
                if output is None or not reference_contract.molt_output_matches(
                    *output
                ):
                    molt_ok = False
                    molt_failure = MoltFailure(
                        phase="run",
                        status="runtime_failed",
                        returncode=0,
                        timed_out=False,
                        elapsed_s=None,
                        detail="intrinsic_oracle_mismatch",
                        message=f"expected stdout {reference_contract.expected_stdout!r} and empty stderr",
                    )
            if molt_ok:
                molt_samples = molt_batch.times_s
                molt_time = statistics.mean(molt_samples)
                stats["molt"] = summarize_samples(molt_samples)
            molt_build = molt_runner.build_s
            molt_size = molt_runner.size_kb
        except BaseException as exc:
            primary = exc
            raise
        finally:
            _cleanup_bench_temp(molt_runner.temp_dir, primary)
    else:
        molt_failure = molt_runner_result
        print(f"Molt build/run failed for {name}.", file=sys.stderr)

    cpython_time = results.get("cpython") if runtime_ok.get("cpython", False) else None
    output_parity = _output_parity_evidence(
        runtime_batches.get("cpython"),
        molt_batch,
        reference_runtime=reference_contract.reference_runtime,
        reference_required=reference_contract.external_baselines,
        reference_reason=reference_contract.reason,
    )
    if output_parity["checked"] and not output_parity["ok"]:
        parity_elapsed_s = molt_time
        molt_ok = False
        molt_time = None
        if molt_failure is None:
            molt_failure = MoltFailure(
                phase="parity",
                status="output_mismatch",
                returncode=0,
                timed_out=False,
                elapsed_s=parity_elapsed_s,
                detail=str(output_parity.get("reason") or "output_mismatch"),
            )
    molt_failure_fields = _molt_failure_json_fields(molt_failure)
    pypy_time = results.get("pypy") if runtime_ok.get("pypy", False) else None
    # Route through the single authority guard: a missing/None/non-positive
    # molt_time (build failure, daemon crash, runaway) yields None - NEVER a
    # finite ratio. A non-ok molt run must not produce a speedup even if a
    # stale molt_time lingered.
    speedup = perf_authority.safe_speedup(cpython_time, molt_time) if molt_ok else None
    # Every emitted molt/X ratio is produced by the SINGLE guarded authority
    # (perf_authority.signed_ratio), in the MOLT_OVER_BASELINE direction
    # (molt_time / baseline_time; < 1.0 means molt is faster). A missing /
    # None / 0 / NaN baseline time (the external-runtime-absent shape) yields
    # value=None, NEVER a finite slowness ratio - the four sibling external
    # ratios previously bypassed the guard entirely. A non-ok molt run forces
    # the molt operand to None so no ratio is produced.
    _molt_time_if_ok = molt_time if molt_ok else None
    _MOB = perf_authority.RatioDirection.MOLT_OVER_BASELINE
    cpython_ratio_block = perf_authority.signed_ratio(
        _molt_time_if_ok, cpython_time, direction=_MOB
    )
    pypy_ratio_block = perf_authority.signed_ratio(
        _molt_time_if_ok, pypy_time, direction=_MOB
    )
    codon_ratio_block = perf_authority.signed_ratio(
        _molt_time_if_ok, codon_time if codon_ok else None, direction=_MOB
    )
    nuitka_ratio_block = perf_authority.signed_ratio(
        _molt_time_if_ok, nuitka_time if nuitka_ok else None, direction=_MOB
    )
    pyodide_ratio_block = perf_authority.signed_ratio(
        _molt_time_if_ok, pyodide_time if pyodide_ok else None, direction=_MOB
    )
    ratio = cpython_ratio_block["value"]
    pypy_ratio = pypy_ratio_block["value"]
    codon_ratio = codon_ratio_block["value"]
    nuitka_ratio = nuitka_ratio_block["value"]
    pyodide_ratio = pyodide_ratio_block["value"]

    def _cell(value: float | None, width: int = 10) -> str:
        if value is None:
            return f"{'n/a':<{width}}"
        return f"{value:<{width}.4f}"

    def _ratio_cell(value: float | None, width: int = 10) -> str:
        if value is None:
            return f"{'n/a':<{width}}"
        return f"{value:<{width}.2f}x"

    cpython_cell = _cell(cpython_time)
    pypy_cell = _cell(pypy_time)
    codon_build_cell = _cell(codon_build)
    codon_run_cell = _cell(codon_time)
    nuitka_build_cell = _cell(nuitka_build)
    nuitka_run_cell = _cell(nuitka_time)
    pyodide_run_cell = _cell(pyodide_time)
    molt_build_cell = _cell(molt_build)
    molt_run_cell = _cell(molt_time)
    molt_size_cell = _cell(molt_size)
    speedup_cell = _ratio_cell(speedup)
    pypy_ratio_cell = _ratio_cell(pypy_ratio)
    codon_ratio_cell = _ratio_cell(codon_ratio)
    nuitka_ratio_cell = _ratio_cell(nuitka_ratio)
    pyodide_ratio_cell = _ratio_cell(pyodide_ratio)

    print(
        f"{name:<30} | {cpython_cell} | {pypy_cell} | {codon_build_cell} | "
        f"{codon_run_cell} | {nuitka_build_cell} | {nuitka_run_cell} | "
        f"{pyodide_run_cell} | {molt_build_cell} | {molt_run_cell} | "
        f"{molt_size_cell} | {speedup_cell} | {pypy_ratio_cell} | "
        f"{codon_ratio_cell} | {nuitka_ratio_cell} | {pyodide_ratio_cell}"
    )

    def _runtime_samples(rt_name: str) -> list[float] | None:
        batch = runtime_batches.get(rt_name)
        return batch.times_s if batch is not None else None

    def _runtime_warmup_samples(rt_name: str) -> list[float] | None:
        batch = runtime_batches.get(rt_name)
        return batch.warmup_times_s if batch is not None else None

    def _optional_samples(batch: SampleBatch | None) -> list[float] | None:
        return batch.times_s if batch is not None else None

    def _optional_warmup_samples(batch: SampleBatch | None) -> list[float] | None:
        return batch.warmup_times_s if batch is not None else None

    workload.verify()
    data[name] = {
        "workload": workload.record,
        "cpython_time_s": cpython_time,
        "cpython_ok": runtime_ok.get("cpython", False),
        "cpython_samples_s": _runtime_samples("cpython"),
        "cpython_warmup_samples_s": _runtime_warmup_samples("cpython"),
        "pypy_time_s": pypy_time,
        "pypy_samples_s": _runtime_samples("pypy"),
        "pypy_warmup_samples_s": _runtime_warmup_samples("pypy"),
        "codon_time_s": codon_time,
        "codon_samples_s": _optional_samples(codon_batch),
        "codon_warmup_samples_s": _optional_warmup_samples(codon_batch),
        "codon_build_s": codon_build,
        "codon_size_kb": codon_size,
        "nuitka_time_s": nuitka_time,
        "nuitka_samples_s": _optional_samples(nuitka_batch),
        "nuitka_warmup_samples_s": _optional_warmup_samples(nuitka_batch),
        "nuitka_build_s": nuitka_build,
        "nuitka_size_kb": nuitka_size,
        "pyodide_time_s": pyodide_time,
        "pyodide_samples_s": _optional_samples(pyodide_batch),
        "pyodide_warmup_samples_s": _optional_warmup_samples(pyodide_batch),
        "pyodide_build_s": pyodide_build,
        "pyodide_size_kb": pyodide_size,
        "molt_time_s": molt_time,
        "molt_samples_s": molt_batch.times_s,
        "molt_warmup_samples_s": molt_batch.warmup_times_s,
        "molt_build_s": molt_build,
        "molt_size_kb": molt_size,
        "molt_speedup": speedup,
        "molt_cpython_ratio": ratio,
        "molt_pypy_ratio": pypy_ratio,
        "molt_codon_ratio": codon_ratio,
        "molt_nuitka_ratio": nuitka_ratio,
        "molt_pyodide_ratio": pyodide_ratio,
        # Explicit direction metadata for every ratio field above, so a
        # downstream/ranking consumer can never misread the sign of a ratio
        # (audit meta-bug item 2). molt_speedup is baseline/molt (>1 = faster);
        # every molt_*_ratio is molt/baseline (<1 = faster).
        "ratio_directions": {
            "molt_speedup": perf_authority.RatioDirection.SPEEDUP.value,
            "molt_cpython_ratio": cpython_ratio_block["direction"],
            "molt_pypy_ratio": pypy_ratio_block["direction"],
            "molt_codon_ratio": codon_ratio_block["direction"],
            "molt_nuitka_ratio": nuitka_ratio_block["direction"],
            "molt_pyodide_ratio": pyodide_ratio_block["direction"],
        },
        "molt_ok": molt_ok,
        "requested_profile": molt_build_profile,
        "build_observation": build_observation,
        **molt_failure_fields,
        "molt_output_parity": output_parity,
        "reference_runtime": reference_contract.reference_runtime,
        "reference_reason": reference_contract.reason,
        "pypy_ok": runtime_ok.get("pypy", False),
        "molt_args": molt_args,
        "run_args": run_args,
        "codon_ok": codon_ok,
        "nuitka_ok": nuitka_ok,
        "pyodide_ok": pyodide_ok,
    }
    # Always serialize per-runtime min/mean/σ so downstream consumers
    # (bench_report, regression checks) see best-achievable + variance without
    # requiring --super-run. `super_stats` is retained under --super-run for the
    # legacy verbose-table consumer.
    data[name]["runtime_stats"] = stats
    if super_run:
        data[name]["super_stats"] = stats
    return data


write_json = bench_reporting.write_json
load_json = bench_reporting.load_json
compare_baseline = bench_reporting.compare_baseline
_summary_path_for_json = bench_reporting.summary_path_for_json
_failure_details_path_for_json = bench_reporting.failure_details_path_for_json
_bench_custody_artifacts = bench_reporting.bench_custody_artifacts
_write_failure_details_jsonl = bench_reporting.write_failure_details_jsonl
_format_summary_seconds = bench_reporting.format_summary_seconds
_render_bench_summary_markdown = bench_reporting.render_bench_summary_markdown


def _molt_failure_detail_records(
    benchmarks: dict[str, object],
) -> dict[str, object]:
    return bench_reporting.molt_failure_detail_records(
        benchmarks,
        bounded_failure_text=_bounded_failure_text,
        max_records=MAX_FAILURE_DETAIL_RECORDS,
    )


def main():
    with ExitStack() as workload_custody:
        return _main(workload_custody)


def _main(workload_custody: ExitStack):
    _enable_line_buffering()
    parser = argparse.ArgumentParser(description="Run Molt benchmark suite.")
    parser.add_argument(
        "--json-out",
        type=Path,
        default=None,
        help="Report JSON (default: unique run under DX artifact root/bench/results)",
    )
    parser.add_argument("--summary-out", type=Path, default=None)
    parser.add_argument("--baseline", type=Path, default=None)
    parser.add_argument("--update-baseline", action="store_true")
    parser.add_argument("--max-regression", type=float, default=0.15)
    parser.add_argument("--samples", type=int, default=None)
    parser.add_argument(
        "--warmup",
        type=int,
        default=None,
        help="Warmup runs per benchmark before sampling (default: 1, or 0 for --smoke).",
    )
    parser.add_argument("--smoke", action="store_true")
    parser.add_argument(
        "--applications",
        action="store_true",
        help="Select sealed real-application workloads only",
    )
    parser.add_argument(
        "--no-cpython",
        action="store_true",
        help="Skip CPython timing lane (useful when focusing on Molt vs external lanes).",
    )
    parser.add_argument("--no-pypy", action="store_true")
    parser.add_argument("--no-codon", action="store_true")
    parser.add_argument("--no-nuitka", action="store_true")
    parser.add_argument("--no-pyodide", action="store_true")
    parser.add_argument(
        "--nuitka-cmd",
        default=None,
        help=(
            "Override Nuitka command prefix, e.g. 'python -m nuitka'. "
            "Default auto-probes `nuitka` then `python -m nuitka`."
        ),
    )
    parser.add_argument(
        "--pyodide-cmd",
        default=None,
        help=(
            "Pyodide run command prefix (also reads MOLT_BENCH_PYODIDE_CMD). "
            "The command must accept `<script> [args...]`."
        ),
    )
    parser.add_argument(
        "--ws",
        action="store_true",
        help="Include websocket wait benchmark (also honors MOLT_BENCH_WS=1).",
    )
    parser.add_argument(
        "--dynamic-builtin-only",
        action="store_true",
        help=(
            "Run only isolated locals/dir/__import__/delattr benchmark slices; "
            "kept out of core throughput KPI lanes."
        ),
    )
    parser.add_argument(
        "--script",
        action="append",
        help="Benchmark a custom script path (repeatable).",
    )
    parser.add_argument(
        "--super",
        action="store_true",
        help="Run all benchmarks 10x and emit mean/median/variance/range stats.",
    )
    parser.add_argument(
        "--tty",
        action="store_true",
        help="Attach subprocesses to a pseudo-TTY for immediate output.",
    )
    parser.add_argument(
        "--runtime-timeout-sec",
        type=float,
        default=None,
        help="Optional per-run timeout in seconds for each benchmark process.",
    )
    parser.add_argument(
        "--molt-profile",
        choices=["dev", "release"],
        default="release",
        help="Build profile used for Molt benchmark binaries (default: release).",
    )
    parser.add_argument(
        "--no-molt-build-cache",
        action="store_true",
        help=(
            "Disable Molt build-cache reads for a deliberate cold rebuild "
            "investigation. Benchmark runs reuse cache by default."
        ),
    )
    args = parser.parse_args()

    if args.super and args.smoke:
        parser.error("--super cannot be combined with --smoke")
    if args.super and args.samples is not None:
        parser.error("--super cannot be combined with --samples")
    if args.dynamic_builtin_only and args.smoke:
        parser.error("--dynamic-builtin-only cannot be combined with --smoke")

    if args.applications and (args.smoke or args.script or args.dynamic_builtin_only):
        parser.error(
            "--applications cannot be combined with another workload selection"
        )
    if args.applications:
        benchmarks = list(bench_suites.APPLICATION_BENCHMARKS)
    elif args.script:
        if args.smoke:
            parser.error("--script cannot be combined with --smoke")
        if args.dynamic_builtin_only:
            parser.error("--script cannot be combined with --dynamic-builtin-only")
        benchmarks = [str(Path(path)) for path in args.script]
        missing = [path for path in benchmarks if not Path(path).exists()]
        if missing:
            parser.error(f"Script(s) not found: {', '.join(missing)}")
    else:
        if args.dynamic_builtin_only:
            benchmarks = list(DYNAMIC_BUILTIN_SLICES)
        else:
            benchmarks = list(SMOKE_BENCHMARKS) if args.smoke else list(BENCHMARKS)
    include_ws = not args.dynamic_builtin_only and (
        args.ws or os.environ.get("MOLT_BENCH_WS") == "1"
    )
    if include_ws:
        for bench in WS_BENCHMARKS:
            if bench not in benchmarks:
                benchmarks.append(bench)
    samples = (
        SUPER_SAMPLES
        if args.super
        else (args.samples if args.samples is not None else (1 if args.smoke else 3))
    )
    use_cpython = not args.no_cpython
    use_pypy = not args.no_pypy
    use_codon = not args.no_codon
    use_nuitka = not args.no_nuitka
    use_pyodide = not args.no_pyodide
    use_tty = args.tty or os.environ.get("MOLT_TTY") == "1"

    bench_suites.validate_benchmark_selection([Path(script) for script in benchmarks])
    use_cpython = use_cpython and any(
        benchmark_reference_contract(script).external_baselines for script in benchmarks
    )
    try:
        cpython = _select_cpython_reference() if use_cpython else None
    except RuntimeError as exc:
        print(f"benchmark CPython admission failed: {exc}", file=sys.stderr)
        raise SystemExit(2) from exc
    cpython_command = cpython.command if cpython is not None else None
    workloads = {
        script: workload_custody.enter_context(
            admit_benchmark_workload(
                Path(script),
                project_root=REPO_ROOT,
                run_args=resolve_benchmark_run_args(script),
                molt_args=molt_args_for_benchmark(script),
                cpython_command=cpython_command,
            )
        )
        for script in benchmarks
    }

    def finish_workload_custody() -> None:
        for workload in workloads.values():
            workload.verify()
        workload_custody.close()

    initial_cleanup_env = ProcessEnvironmentBuilder(
        _canonical_bench_env(_base_python_env(), create_dirs=False)
    )
    json_out = args.json_out
    if json_out is None:
        timestamp = dt.datetime.now(dt.timezone.utc).strftime("%Y%m%d_%H%M%S")
        # Reports are execution artifacts. Keep the checked baseline's source
        # location separate, and give sidecars a unique directory for this run.
        run_dir = (
            dx_artifact_root(REPO_ROOT, initial_cleanup_env)
            / "bench"
            / "results"
            / f"{timestamp}-{uuid.uuid4().hex}"
        )
        json_out = run_dir / "bench.json"
    json_out = _admit_bench_output(json_out, initial_cleanup_env, option="--json-out")
    summary_out = _summary_path_for_json(json_out, args.summary_out)
    summary_out = _admit_bench_output(
        summary_out, initial_cleanup_env, option="--summary-out"
    )
    baseline_path = args.baseline
    if args.update_baseline:
        baseline_path = _admit_bench_output(
            baseline_path if baseline_path is not None else DEFAULT_BASELINE_PATH,
            initial_cleanup_env,
            option="--update-baseline",
        )
    artifact_root = json_out.parent
    failure_details_path = _admit_bench_output(
        _failure_details_path_for_json(json_out),
        initial_cleanup_env,
        option="molt_failure_details_jsonl",
    )
    custody_artifacts = _bench_custody_artifacts(
        json_out=json_out,
        summary_out=summary_out,
        artifact_root=artifact_root,
        failure_details_path=failure_details_path,
    )

    custody_artifacts.update(
        _admit_bench_guard_artifacts(artifact_root, initial_cleanup_env)
    )
    initial_cleanup_env["MOLT_BENCH_DAEMON_CLEANUP_REASON"] = "bench_start"
    initial_cleanup_env = ProcessEnvironment(initial_cleanup_env)
    _prune_backend_daemons(initial_cleanup_env)

    warmup = args.warmup if args.warmup is not None else (0 if args.smoke else 1)
    results = bench_results(
        benchmarks,
        samples,
        warmup,
        use_cpython,
        use_pypy,
        use_codon,
        use_nuitka,
        use_pyodide,
        args.super,
        args.runtime_timeout_sec,
        args.molt_profile,
        workloads=workloads,
        tty=use_tty,
        nuitka_cmd=args.nuitka_cmd,
        pyodide_cmd=args.pyodide_cmd,
        use_molt_build_cache=not args.no_molt_build_cache,
        artifact_root=artifact_root,
        cpython=cpython,
    )

    load_avg = None
    try:
        load_avg = os.getloadavg()
    except (AttributeError, OSError):
        load_avg = None

    failure_details = _molt_failure_detail_records(results)
    # The logical request is a label, not a physical Cargo profile. Each
    # benchmark retains the producer's actual selected-profile observation.
    # This lane remains noncanonical regardless of the observed selections.
    payload = {
        "schema_version": 1,
        "created_at": dt.datetime.now(dt.timezone.utc).isoformat(),
        "git_rev": _git_rev(),
        "provenance": perf_authority.non_canonical_provenance(
            requested_profile=args.molt_profile,
            source="tools/bench.py",
            git_rev=_git_rev(),
        ),
        "super_run": args.super,
        "samples": samples,
        "warmup": warmup,
        "timing_mode": "warm_throughput" if warmup > 0 else "cold_first_run",
        "system": {
            "platform": _platform_label(),
            "python": platform.python_version(),
            "machine": platform.machine(),
            "cpu_count": os.cpu_count(),
            "load_avg": load_avg,
        },
        "memory_guard": harness_memory_guard.limits_summary(
            harness_memory_guard.limits_from_env("MOLT_BENCH")
        ),
        "custody_artifacts": custody_artifacts,
        "molt_failure_details": failure_details,
        "benchmarks": results,
    }

    _write_failure_details_jsonl(failure_details_path, failure_details)
    write_json(json_out, payload, validate_inputs=finish_workload_custody)
    summary_out.parent.mkdir(parents=True, exist_ok=True)
    summary_out.write_text(_render_bench_summary_markdown(payload), encoding="utf-8")

    if _has_native_output_parity_failures(payload):
        print(
            f"Native Molt output parity failed; evidence written to {json_out}.",
            file=sys.stderr,
        )
        raise SystemExit(1)

    if args.update_baseline:
        assert baseline_path is not None
        write_json(baseline_path, payload)
        print(f"Baseline updated: {baseline_path}")
        return

    if baseline_path is None or not baseline_path.exists():
        return

    baseline = load_json(baseline_path)
    regressions = compare_baseline(payload, baseline, args.max_regression)
    if regressions:
        print("Performance regression detected:")
        for line in regressions:
            print(f"  - {line}")
        raise SystemExit(1)


if __name__ == "__main__":
    main()

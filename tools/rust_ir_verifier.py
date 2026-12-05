"""Long-lived transport client for the canonical Rust SimpleIR verifier."""

from __future__ import annotations

import atexit
import hashlib
import ctypes
from ctypes import wintypes
from contextlib import ExitStack
import json
import math
import os
import queue
import subprocess
import sys
import threading
from collections.abc import Sequence
from collections.abc import Mapping
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[1]
SRC = ROOT / "src"


from molt.process_environment import ProcessEnvironment  # noqa: E402
from molt.cargo_execution_policy import require_cargo_build_capacity  # noqa: E402
from molt.dx import development_artifact_env  # noqa: E402
from molt.file_locks import _acquire_file_lock, _release_file_lock  # noqa: E402
from molt.checkout_state import (  # noqa: E402
    checkout_state_command_roots,
    checkout_state_environment_roots,
    checkout_state_use,
)
from tools.command_execution import CommandExecutor  # noqa: E402
from molt.windows_process_api import bind_process_query_api  # noqa: E402

_BINARY_NAME = "molt-ir-verify.exe" if os.name == "nt" else "molt-ir-verify"
_BUILD_LOCK = threading.Lock()
# Cargo's uplifted binary path -> this process's pinned executable.
_BINARY_READY: dict[Path, Path] = {}
# Cargo builds of molt-ir may take minutes cold; callers serialize on the lock.
_BUILD_LOCK_TIMEOUT_S = 1800.0
_PIN_DIRECTORY = "molt-ir-verify-pins"
_PROCESS_LOCAL_LOCK = threading.Lock()
_COMMANDS = CommandExecutor.for_file(__file__, stem="MOLT_IR_VERIFY")
_DEFAULT_REQUEST_TIMEOUT_SECONDS = 60.0


def _request_timeout_seconds(env: Mapping[str, str]) -> float:
    raw = env.get("MOLT_IR_VERIFIER_REQUEST_TIMEOUT_SEC", "").strip()
    if not raw:
        return _DEFAULT_REQUEST_TIMEOUT_SECONDS
    try:
        timeout = float(raw)
    except ValueError as exc:
        raise ValueError("IR verifier request timeout must be numeric") from exc
    if not math.isfinite(timeout) or timeout <= 0:
        raise ValueError("IR verifier request timeout must be finite and positive")
    return timeout


def _process_metrics(pid: int) -> tuple[float, int]:
    if os.name == "nt":

        class MemoryCounters(ctypes.Structure):
            _fields_ = [
                ("cb", ctypes.c_ulong),
                ("page_fault_count", ctypes.c_ulong),
                ("peak_working_set_size", ctypes.c_size_t),
                ("working_set_size", ctypes.c_size_t),
                ("quota_peak_paged_pool_usage", ctypes.c_size_t),
                ("quota_paged_pool_usage", ctypes.c_size_t),
                ("quota_peak_non_paged_pool_usage", ctypes.c_size_t),
                ("quota_non_paged_pool_usage", ctypes.c_size_t),
                ("pagefile_usage", ctypes.c_size_t),
                ("peak_pagefile_usage", ctypes.c_size_t),
                ("private_usage", ctypes.c_size_t),
            ]

        kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
        bind_process_query_api(kernel32)
        kernel32.K32GetProcessMemoryInfo.argtypes = [
            ctypes.c_void_p,
            ctypes.POINTER(MemoryCounters),
            ctypes.c_ulong,
        ]
        kernel32.K32GetProcessMemoryInfo.restype = ctypes.c_int
        handle = kernel32.OpenProcess(0x1410, False, pid)
        if not handle:
            return (0.0, 0)
        try:
            created = wintypes.FILETIME()
            exited = wintypes.FILETIME()
            kernel = wintypes.FILETIME()
            user = wintypes.FILETIME()
            cpu_seconds = 0.0
            if kernel32.GetProcessTimes(
                handle,
                ctypes.byref(created),
                ctypes.byref(exited),
                ctypes.byref(kernel),
                ctypes.byref(user),
            ):
                kernel_ticks = (kernel.dwHighDateTime << 32) | kernel.dwLowDateTime
                user_ticks = (user.dwHighDateTime << 32) | user.dwLowDateTime
                cpu_seconds = (kernel_ticks + user_ticks) / 10_000_000
            counters = MemoryCounters()
            counters.cb = ctypes.sizeof(counters)
            peak_rss = 0
            if kernel32.K32GetProcessMemoryInfo(
                handle,
                ctypes.byref(counters),
                counters.cb,
            ):
                peak_rss = int(counters.peak_working_set_size)
            return (cpu_seconds, peak_rss)
        finally:
            kernel32.CloseHandle(handle)
    if sys.platform == "darwin":

        class ProcTaskInfo(ctypes.Structure):
            _fields_ = [
                ("virtual_size", ctypes.c_uint64),
                ("resident_size", ctypes.c_uint64),
                ("total_user", ctypes.c_uint64),
                ("total_system", ctypes.c_uint64),
                ("threads_user", ctypes.c_uint64),
                ("threads_system", ctypes.c_uint64),
                ("policy", ctypes.c_int32),
                ("faults", ctypes.c_int32),
                ("pageins", ctypes.c_int32),
                ("cow_faults", ctypes.c_int32),
                ("messages_sent", ctypes.c_int32),
                ("messages_received", ctypes.c_int32),
                ("syscalls_mach", ctypes.c_int32),
                ("syscalls_unix", ctypes.c_int32),
                ("context_switches", ctypes.c_int32),
                ("thread_count", ctypes.c_int32),
                ("running_threads", ctypes.c_int32),
                ("priority", ctypes.c_int32),
            ]

        try:
            libproc = ctypes.CDLL("/usr/lib/libproc.dylib", use_errno=True)
            proc_pidinfo = libproc.proc_pidinfo
            proc_pidinfo.argtypes = [
                ctypes.c_int,
                ctypes.c_int,
                ctypes.c_uint64,
                ctypes.c_void_p,
                ctypes.c_int,
            ]
            proc_pidinfo.restype = ctypes.c_int
            task = ProcTaskInfo()
            written = proc_pidinfo(
                pid,
                4,  # PROC_PIDTASKINFO
                0,
                ctypes.byref(task),
                ctypes.sizeof(task),
            )
            if written == ctypes.sizeof(task):
                cpu_seconds = (task.total_user + task.total_system) / 1_000_000_000
                return cpu_seconds, int(task.resident_size)
        except (AttributeError, OSError):
            pass
        return (0.0, 0)
    stat_path = Path(f"/proc/{pid}/stat")
    status_path = Path(f"/proc/{pid}/status")
    try:
        stat_fields = stat_path.read_text(encoding="utf-8").split()
        clock_ticks = int(os.sysconf("SC_CLK_TCK"))
        cpu_seconds = (int(stat_fields[13]) + int(stat_fields[14])) / clock_ticks
        peak_rss = 0
        for line in status_path.read_text(encoding="utf-8").splitlines():
            if line.startswith("VmHWM:"):
                peak_rss = int(line.split()[1]) * 1024
                break
        return (cpu_seconds, peak_rss)
    except (FileNotFoundError, IndexError, OSError, ValueError):
        return (0.0, 0)


def _verifier_environment() -> ProcessEnvironment:
    return development_artifact_env(ROOT)


_BUILD_COMMAND = (
    "cargo",
    "build",
    "--locked",
    "-p",
    "molt-ir",
    "--bin",
    "molt-ir-verify",
)


def verifier_binary(*, env: Mapping[str, str] | None = None) -> Path:
    """Build the verifier and return a pinned executable no Cargo run touches.

    Cargo uplifts ``target/debug/molt-ir-verify`` by removing the old name and
    linking the new one, even for a fresh build. Parallel test workers each
    build it, so one worker's uplift could remove the name between another's
    build and its check or spawn ("build did not produce", 2026-11-06). Builds
    now serialize on a cross-process lock, and each caller runs a hard link of
    the built binary under ``molt-ir-verify-pins``, keyed by its content.
    """
    env = _verifier_environment() if env is None else env
    target_root = Path(env["CARGO_TARGET_DIR"])
    uplifted = target_root / "debug" / _BINARY_NAME
    with _BUILD_LOCK:
        pinned = _BINARY_READY.get(uplifted)
        # A completed use may be retired before the next verifier starts.
        # The process-local receipt cannot prove that its binary still exists.
        if pinned is not None and pinned.is_file():
            return pinned
        # Cargo compiles whenever the binary is stale; below the build
        # floor no Cargo starts, even for an up-to-date binary.
        require_cargo_build_capacity(_BUILD_COMMAND, cwd=ROOT, env=env)
        lock_path = target_root / _PIN_DIRECTORY / ".build.lock"
        lock_path.parent.mkdir(parents=True, exist_ok=True)
        handle = _acquire_file_lock(
            lock_path,
            timeout_s=_BUILD_LOCK_TIMEOUT_S,
            timeout_message=(
                f"another Rust IR verifier build held {lock_path} for "
                f"{_BUILD_LOCK_TIMEOUT_S:.0f} s"
            ),
        )
        try:
            _COMMANDS.run(list(_BUILD_COMMAND), cwd=ROOT, env=env, check=True)
            pinned = _pin_uplifted_binary(uplifted, lock_path.parent)
        finally:
            _release_file_lock(handle)
        _BINARY_READY[uplifted] = pinned
        return pinned


def _pin_uplifted_binary(uplifted: Path, pins: Path) -> Path:
    """Hard-link Cargo's uplifted binary to a name keyed by its content.

    The caller holds the build lock. Workers whose builds produced the same
    bytes share one pin. No pin is ever removed here: another worker may be
    starting it (removing live pins killed concurrent verifiers with SIGKILL
    in a 4-worker run, 2026-11-06). Pins grow only with real rebuilds and go
    with the checkout target when its retirement admits it.
    """
    staging = pins / f".{_BINARY_NAME}.{os.getpid()}.{threading.get_ident()}.tmp"
    staging.unlink(missing_ok=True)
    try:
        os.link(uplifted, staging)
    except FileNotFoundError as exc:
        raise FileNotFoundError(
            f"Rust IR verifier build did not produce {uplifted}"
        ) from exc
    try:
        digest = hashlib.sha256(staging.read_bytes()).hexdigest()[:24]
        pinned = pins / digest / _BINARY_NAME
        if not pinned.is_file():
            pinned.parent.mkdir(exist_ok=True)
            os.replace(staging, pinned)
    finally:
        staging.unlink(missing_ok=True)
    return pinned


class RustIrVerifier:
    """One owned verifier process serving arbitrarily many IR documents."""

    def __init__(
        self,
        *,
        command: Sequence[str] | None = None,
        env: Mapping[str, str] | None = None,
        request_timeout_seconds: float | None = None,
    ) -> None:
        env = _verifier_environment() if env is None else ProcessEnvironment(env)
        resolved_command = None if command is None else [str(part) for part in command]
        if resolved_command == []:
            raise ValueError("IR verifier command must not be empty")
        self._request_timeout_seconds = (
            _request_timeout_seconds(env)
            if request_timeout_seconds is None
            else request_timeout_seconds
        )
        if (
            not math.isfinite(self._request_timeout_seconds)
            or self._request_timeout_seconds <= 0
        ):
            raise ValueError("IR verifier request timeout must be finite and positive")
        self._responses: queue.Queue[str | None] = queue.Queue()
        self._reader: threading.Thread | None = None
        self._lifetime_peak_rss_bytes = 0
        self._next_request_id = 0
        self._request_lock = threading.Lock()
        self._state_use = ExitStack()
        self._process: subprocess.Popen[str] | None = None
        # Install a durable owner before a child can exist. A failed reader
        # start followed by failed termination must survive traceback/GC.
        atexit.register(self.close)
        try:
            self._state_use.enter_context(
                checkout_state_use(
                    checkout_state_environment_roots(ROOT, env, cwd=ROOT)
                )
            )
            if resolved_command is None:
                resolved_command = [str(verifier_binary(env=env))]
            self._state_use.enter_context(
                checkout_state_use(
                    checkout_state_command_roots(ROOT, env, resolved_command, cwd=ROOT)
                )
            )
            self._process = _COMMANDS.start_owned(
                resolved_command,
                cwd=ROOT,
                env=env,
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
                encoding="utf-8",
                bufsize=1,
            )
        except BaseException:
            self.close(graceful=False)
            raise
        try:
            self._reader = threading.Thread(
                target=self._read_responses,
                name=f"molt-ir-verifier-reader-{self._process.pid}",
                daemon=True,
            )
            self._reader.start()
        except BaseException:
            self.close(graceful=False)
            raise

    def _read_responses(self) -> None:
        process = self._process
        assert process is not None
        stdout = process.stdout
        if stdout is None:
            self._responses.put(None)
            return
        try:
            for line in stdout:
                self._responses.put(line)
        finally:
            self._responses.put(None)

    @property
    def pid(self) -> int:
        process = self._process
        assert process is not None
        return process.pid

    def verify(
        self,
        ir: dict[str, Any],
        *,
        request_id: int | None = None,
        timeout_seconds: float | None = None,
    ) -> dict[str, Any]:
        with self._request_lock:
            return self._verify_locked(
                ir,
                request_id=request_id,
                timeout_seconds=timeout_seconds,
            )

    def _verify_locked(
        self,
        ir: dict[str, Any],
        *,
        request_id: int | None,
        timeout_seconds: float | None,
    ) -> dict[str, Any]:
        process = self._process
        assert process is not None
        if process.poll() is not None:
            raise RuntimeError(self._process_failure("before request"))
        if process.stdin is None or process.stdout is None:
            raise RuntimeError("Rust IR verifier pipes are unavailable")
        cpu_before, _peak_before = _process_metrics(self.pid)
        if request_id is None:
            request_id = self._next_request_id
            self._next_request_id += 1
        elif request_id < 0:
            raise ValueError("Rust IR verifier request id must be nonnegative")
        else:
            self._next_request_id = max(self._next_request_id, request_id + 1)
        request = json.dumps(
            {"id": request_id, "ir": ir},
            separators=(",", ":"),
            allow_nan=False,
        )
        process.stdin.write(request + "\n")
        process.stdin.flush()
        request_timeout = (
            self._request_timeout_seconds
            if timeout_seconds is None
            else timeout_seconds
        )
        if not math.isfinite(request_timeout) or request_timeout <= 0:
            raise ValueError("IR verifier request timeout must be finite and positive")
        try:
            response = self._responses.get(timeout=request_timeout)
        except queue.Empty as exc:
            self.close(graceful=False)
            raise TimeoutError(
                f"Rust IR verifier request {request_id} exceeded {request_timeout:.3f}s"
            ) from exc
        if response is None:
            raise RuntimeError(self._process_failure("before response"))
        payload = json.loads(response)
        if not isinstance(payload, dict):
            raise RuntimeError("Rust IR verifier response is not an object")
        if payload.get("schema") != "molt.simple-ir-verification.v1":
            raise RuntimeError("Rust IR verifier response schema mismatch")
        transport_error = payload.get("transport_error")
        if transport_error is not None:
            raise ValueError(f"invalid SimpleIR transport: {transport_error}")
        if payload.get("id") != request_id:
            raise RuntimeError(
                "Rust IR verifier response id mismatch: "
                f"expected {request_id}, got {payload.get('id')!r}"
            )
        report = payload.get("report")
        if not isinstance(report, dict):
            raise RuntimeError("Rust IR verifier response has no report")
        cpu_after, rss_after = _process_metrics(self.pid)
        self._lifetime_peak_rss_bytes = max(
            self._lifetime_peak_rss_bytes,
            rss_after,
        )
        report["verifier_process"] = {
            "pid": self.pid,
            "cpu_seconds": max(0.0, cpu_after - cpu_before),
            "lifetime_peak_rss_bytes": self._lifetime_peak_rss_bytes,
        }
        return report

    def _process_failure(self, phase: str) -> str:
        process = self._process
        assert process is not None
        stderr = ""
        if process.stderr is not None and process.poll() is not None:
            stderr = process.stderr.read().strip()
        return f"Rust IR verifier exited {process.returncode} {phase}" + (
            f": {stderr}" if stderr else ""
        )

    def close(self, *, graceful: bool = True) -> None:
        process = self._process
        if process is not None and process.poll() is None:
            if graceful and process.stdin is not None:
                process.stdin.close()
            if not graceful:
                process.terminate()
            try:
                process.wait(timeout=5.0 if graceful else 1.0)
            except subprocess.TimeoutExpired:
                # Exact child custody: this object created this verifier process.
                if graceful:
                    process.terminate()
                    try:
                        process.wait(timeout=1.0)
                    except subprocess.TimeoutExpired:
                        process.kill()
                        process.wait(timeout=1.0)
                else:
                    process.kill()
                    process.wait(timeout=1.0)
        if self._reader is not None and self._reader.ident is not None:
            self._reader.join(timeout=1.0)
        # Release only after the owned child has actually exited. Failed
        # termination keeps its state pinned instead of authorizing deletion.
        self._state_use.close()
        atexit.unregister(self.close)


_PROCESS_LOCAL_VERIFIER: RustIrVerifier | None = None


def verify_ir(
    ir: dict[str, Any],
    *,
    request_id: int | None = None,
    timeout_seconds: float | None = None,
) -> dict[str, Any]:
    global _PROCESS_LOCAL_VERIFIER
    with _PROCESS_LOCAL_LOCK:
        if _PROCESS_LOCAL_VERIFIER is None:
            _PROCESS_LOCAL_VERIFIER = RustIrVerifier()
        verifier = _PROCESS_LOCAL_VERIFIER
        try:
            return verifier.verify(
                ir,
                request_id=request_id,
                timeout_seconds=timeout_seconds,
            )
        except (RuntimeError, TimeoutError):
            if _PROCESS_LOCAL_VERIFIER is verifier:
                _PROCESS_LOCAL_VERIFIER = None
            verifier.close()
            raise


def close_process_local_verifier() -> None:
    global _PROCESS_LOCAL_VERIFIER
    with _PROCESS_LOCAL_LOCK:
        verifier = _PROCESS_LOCAL_VERIFIER
        _PROCESS_LOCAL_VERIFIER = None
    if verifier is not None:
        verifier.close()


def process_local_verifier_pid() -> int | None:
    with _PROCESS_LOCAL_LOCK:
        verifier = _PROCESS_LOCAL_VERIFIER
    return None if verifier is None else verifier.pid

"""Long-lived transport client for the canonical Rust SimpleIR verifier."""

from __future__ import annotations

import atexit
from contextlib import ExitStack
import json
import math
import os
import queue
import subprocess
import threading
from collections.abc import Mapping, Sequence
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[1]
SRC = ROOT / "src"


from molt.process_environment import ProcessEnvironment  # noqa: E402
from tools.disk_guard import admit_cargo_build_capacity  # noqa: E402
from molt.dx import development_artifact_env  # noqa: E402
from molt.checkout_state import (  # noqa: E402
    checkout_state_command_roots,
    checkout_state_environment_roots,
    checkout_state_use,
)
from tools.command_execution import CommandExecutor  # noqa: E402
from molt.ir_verification import VerificationResult, decode_verification  # noqa: E402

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


def _verifier_environment() -> ProcessEnvironment:
    return development_artifact_env(ROOT)


def verifier_binary(*, env: Mapping[str, str] | None = None) -> Path:
    """Use the same immutable generation and build admission as other host tools."""
    from molt.cargo_execution_policy import cargo_profile_directory
    from molt.cli.backend_binary import _ensure_backend_binary
    from molt.cli.command_runtime import _resolve_timeout_env
    from molt.cli.rust_cpu_policy import RustCpuPolicy
    from molt.dx import project_cargo_target_dir
    from molt.host_tool_products import HostToolProduct

    product = HostToolProduct.IR_VERIFIER
    env = _verifier_environment() if env is None else env
    timeout, error = _resolve_timeout_env("MOLT_CARGO_TIMEOUT", environment=env)
    if error:
        raise RuntimeError(error)
    target = project_cargo_target_dir(ROOT, env)
    profile = "dev"
    coordinate = (
        target
        / cargo_profile_directory(profile)
        / product.executable_name(os_name=os.name, features=product.required_features)
    )
    admit_cargo_build_capacity(
        ("cargo", "build", "--target-dir", str(target)), cwd=ROOT, env=env
    )
    result = _ensure_backend_binary(
        coordinate,
        cargo_timeout=timeout,
        json_output=True,
        cargo_profile=profile,
        project_root=ROOT,
        backend_features=product.required_features,
        rust_cpu=RustCpuPolicy.BASELINE,
        product=product,
        environment=env,
    )
    if not result or result.binary is None:
        raise RuntimeError(f"IR verifier admission failed: {result.message}")
    return result.binary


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
        self._requests: queue.SimpleQueue[str | None] = queue.SimpleQueue()
        self._responses: queue.SimpleQueue[str | None] = queue.SimpleQueue()
        self._transport: threading.Thread | None = None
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
            self._transport = threading.Thread(
                target=self._exchange,
                name=f"molt-ir-verifier-transport-{self._process.pid}",
                daemon=True,
            )
            self._transport.start()
        except BaseException:
            self.close(graceful=False)
            raise

    def _exchange(self) -> None:
        """One ordered request in flight. Both directions share its deadline."""
        process = self._process
        assert process is not None
        stdin, stdout = process.stdin, process.stdout
        assert stdin is not None and stdout is not None
        try:
            while (request := self._requests.get()) is not None:
                stdin.write(request)
                stdin.write("\n")
                stdin.flush()
                del request
                line = stdout.readline()
                if not line:
                    break
                self._responses.put(line)
                del line
        except (OSError, ValueError):
            # Termination on timeout can interrupt either pipe.
            pass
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
    ) -> VerificationResult:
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
    ) -> VerificationResult:
        process = self._process
        assert process is not None
        if process.poll() is not None:
            raise RuntimeError(self._process_failure("before request"))
        if process.stdin is None or process.stdout is None:
            raise RuntimeError("Rust IR verifier pipes are unavailable")
        request_timeout = (
            self._request_timeout_seconds
            if timeout_seconds is None
            else timeout_seconds
        )
        if not math.isfinite(request_timeout) or request_timeout <= 0:
            raise ValueError("IR verifier request timeout must be finite and positive")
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
        self._requests.put(request)
        del request
        try:
            response = self._responses.get(timeout=request_timeout)
        except queue.Empty as exc:
            self.close(graceful=False)
            raise TimeoutError(
                f"Rust IR verifier request {request_id} exceeded {request_timeout:.3f}s"
            ) from exc
        if response is None:
            raise RuntimeError(self._process_failure("before response"))
        return decode_verification(response, request_id, pid=self.pid)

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
        self._requests.put(None)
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
        if self._transport is not None and self._transport.ident is not None:
            self._transport.join(timeout=1.0)
        # Release only after the owned child has actually exited. Failed
        # termination keeps its state pinned instead of authorizing deletion.
        self._state_use.close()
        atexit.unregister(self.close)


_PROCESS_LOCAL_VERIFIER: RustIrVerifier | None = None


def _process_local_verifier_locked() -> RustIrVerifier:
    global _PROCESS_LOCAL_VERIFIER
    if _PROCESS_LOCAL_VERIFIER is None:
        _PROCESS_LOCAL_VERIFIER = RustIrVerifier()
    return _PROCESS_LOCAL_VERIFIER


def start_process_local_verifier() -> None:
    """Start the owned child before any source worker's deadline begins."""
    with _PROCESS_LOCAL_LOCK:
        _process_local_verifier_locked()


def verify_ir(
    ir: dict[str, Any],
    *,
    request_id: int | None = None,
    timeout_seconds: float | None = None,
) -> VerificationResult:
    global _PROCESS_LOCAL_VERIFIER
    with _PROCESS_LOCAL_LOCK:
        verifier = _process_local_verifier_locked()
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

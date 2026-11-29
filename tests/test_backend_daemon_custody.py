from __future__ import annotations

import os
from pathlib import Path
import signal
import time

import pytest

from molt import backend_daemon_custody as custody
from molt.backend_executable_names import is_host_tool_executable_name
from tools import memory_guard
from tools.memory_guard_core import process_custody
from molt import process_model
from tests.process_guard_common import (
    HUNG_CHILD_SOURCE,
    install_thread_module_view,
)

# These tests fake process data the session sentinel also reads.
pytestmark = pytest.mark.usefixtures("session_sentinel_paused")


@pytest.mark.parametrize("image", ["molt-wasm-facts", "molt-wasm-facts.host_tool.exe"])
def test_host_scanners_cannot_be_adopted_as_backend_daemons(image: str) -> None:
    assert is_host_tool_executable_name(image)
    assert not custody._command_executable_matches_backend(image, None)


def _identity(tmp_path: Path, *, pid: int = 101) -> custody.BackendDaemonIdentity:
    backend_bin = tmp_path / "target" / "debug" / "molt-backend"
    socket_path = tmp_path / "daemon.sock"
    return custody.BackendDaemonIdentity(
        pid=pid,
        socket_path=socket_path,
        project_root=tmp_path,
        cargo_profile="dev-fast",
        config_digest="abc123",
        backend_bin=backend_bin,
        created_at=1_700_000_000.0,
        started_at_ns=111,
        command=f"{backend_bin} --daemon --socket {socket_path}",
    )


def _backend_daemon_force_kill_signal() -> int:
    return getattr(signal, "SIGKILL", signal.SIGTERM)


def _daemon_sample(
    identity: custody.BackendDaemonIdentity,
    *,
    command: str | None = None,
    started_at_ns: int | None = 111,
) -> memory_guard.ProcessSample:
    return memory_guard.ProcessSample(
        pid=identity.pid,
        ppid=1,
        pgid=identity.pid,
        rss_kb=1,
        command=command
        if command is not None
        else f"{identity.backend_bin} --daemon --socket {identity.socket_path}",
        started_at_ns=started_at_ns,
    )


def _patch_memory_guard_termination(
    monkeypatch,
    *,
    samples,
    signals: list[int],
) -> None:
    monkeypatch.setattr(custody, "_load_memory_guard_module", lambda: memory_guard)
    monkeypatch.setattr(memory_guard, "sample_processes", samples)
    monkeypatch.setattr(
        memory_guard,
        "_pid_exited_or_unobservable",
        lambda pid, *, grace: False,
    )
    # The guard signals through process_custody, which reads its own os and
    # time; other threads use both modules, so the fakes answer this thread.
    guard_modules = (memory_guard, process_custody, process_model)
    install_thread_module_view(
        monkeypatch,
        "os",
        os,
        *guard_modules,
        getpid=lambda: 999_999,
        getpgrp=lambda: 999_999,
        kill=lambda pid, sig: None if sig == 0 else signals.append(sig),
    )
    install_thread_module_view(
        monkeypatch, "time", time, *guard_modules, sleep=lambda seconds: None
    )


def test_backend_daemon_identity_roundtrip_and_rejects_malformed(
    tmp_path: Path,
) -> None:
    identity = _identity(tmp_path)
    identity_path = tmp_path / "state" / "molt-backend.identity.json"

    custody.write_backend_daemon_identity(identity_path, identity)

    assert custody.read_backend_daemon_identity(identity_path) == identity

    identity_path.write_text('{"schema":"wrong","pid":101}\n', encoding="utf-8")

    assert custody.read_backend_daemon_identity(identity_path) is None


def test_backend_daemon_command_match_requires_daemon_backend_and_socket(
    tmp_path: Path,
) -> None:
    identity = _identity(tmp_path)
    command = f"{identity.backend_bin} --daemon --socket {identity.socket_path}"

    assert custody.backend_daemon_command_matches_identity(
        command,
        backend_bin=identity.backend_bin,
        socket_path=identity.socket_path,
    )
    spaced_backend_bin = tmp_path / "target with space" / "debug" / "molt-backend"
    spaced_socket_path = tmp_path / "socket dir" / "daemon.sock"
    quoted_command = f'"{spaced_backend_bin}" --daemon --socket "{spaced_socket_path}"'
    assert custody.backend_daemon_command_matches_identity(
        quoted_command,
        backend_bin=spaced_backend_bin,
        socket_path=spaced_socket_path,
    )
    assert not custody.backend_daemon_command_matches_identity(
        f"{identity.backend_bin} --socket {identity.socket_path}",
        backend_bin=identity.backend_bin,
        socket_path=identity.socket_path,
    )
    assert not custody.backend_daemon_command_matches_identity(
        f"{identity.backend_bin} --daemon --socket {tmp_path / 'other.sock'}",
        backend_bin=identity.backend_bin,
        socket_path=identity.socket_path,
    )
    assert not custody.backend_daemon_command_matches_identity(
        f"/bin/sleep 999 --daemon --socket {identity.socket_path}",
        backend_bin=identity.backend_bin,
        socket_path=identity.socket_path,
    )


def test_backend_daemon_identity_rejects_live_foreign_pid(
    tmp_path: Path,
    monkeypatch,
) -> None:
    identity = _identity(tmp_path)
    monkeypatch.setattr(process_model, "pid_alive", lambda pid: pid == identity.pid)
    monkeypatch.setattr(custody, "_process_command", lambda pid: "/bin/sleep 999")

    assert not custody.backend_daemon_identity_is_verified(
        identity,
        allow_health_probe=False,
    )


def test_backend_daemon_identity_health_probe_cannot_substitute_for_process_identity(
    tmp_path: Path,
    monkeypatch,
) -> None:
    identity = _identity(tmp_path)
    monkeypatch.setattr(process_model, "pid_alive", lambda pid: pid == identity.pid)
    monkeypatch.setattr(custody, "_process_command", lambda pid: "/bin/sleep 999")

    assert not custody.backend_daemon_identity_is_verified(
        identity,
        allow_health_probe=True,
        health_probe=lambda path, timeout: (True, {"pid": identity.pid}),
    )
    assert not custody.backend_daemon_identity_is_verified(
        identity,
        allow_health_probe=True,
        health_probe=lambda path, timeout: (True, {"pid": identity.pid + 1}),
    )


def test_backend_daemon_identity_from_health_requires_spawn_generation(
    tmp_path: Path,
) -> None:
    identity = _identity(tmp_path)

    assert (
        custody.backend_daemon_identity_from_health(
            {"pid": identity.pid, "spawn_config_digest": "other"},
            socket_path=identity.socket_path,
            project_root=identity.project_root,
            cargo_profile=identity.cargo_profile,
            slot_digest=None,
            config_digest=identity.config_digest,
            backend_bin=identity.backend_bin,
        )
        is None
    )

    adopted = custody.backend_daemon_identity_from_health(
        {"pid": identity.pid, "spawn_config_digest": identity.config_digest},
        socket_path=identity.socket_path,
        project_root=identity.project_root,
        cargo_profile=identity.cargo_profile,
        slot_digest=None,
        config_digest=identity.config_digest,
        backend_bin=identity.backend_bin,
    )

    assert adopted is not None
    assert adopted.pid == identity.pid


def test_backend_daemon_termination_never_signals_unverified_identity(
    tmp_path: Path,
    monkeypatch,
) -> None:
    identity = _identity(tmp_path)
    signals: list[int] = []
    monkeypatch.setattr(process_model, "pid_alive", lambda pid: True)
    monkeypatch.setattr(custody, "_process_command", lambda pid: "/bin/sleep 999")
    _patch_memory_guard_termination(
        monkeypatch,
        samples=lambda: {
            identity.pid: _daemon_sample(identity, command="/bin/sleep 999"),
        },
        signals=signals,
    )

    assert not custody.terminate_backend_daemon_identity(identity)
    assert signals == []


def test_backend_daemon_termination_revalidates_before_sigkill(
    tmp_path: Path,
    monkeypatch,
) -> None:
    identity = _identity(tmp_path)
    signals: list[int] = []
    monkeypatch.setattr(process_model, "pid_alive", lambda pid: True)
    original = _daemon_sample(identity, started_at_ns=111)
    reused = _daemon_sample(identity, command="/bin/sleep 999", started_at_ns=222)

    # PID replacement follows the first TERM, independent of sampler call count.
    def samples():
        return {identity.pid: reused if signals else original}

    _patch_memory_guard_termination(
        monkeypatch,
        samples=samples,
        signals=signals,
    )

    assert custody.terminate_backend_daemon_identity(identity, grace=0.01)
    assert signals == [signal.SIGTERM]


def test_backend_daemon_termination_keeps_identity_after_protective_fallback_skip(
    tmp_path: Path,
    monkeypatch,
) -> None:
    target = tmp_path / "target"
    daemon_root = target / ".molt_state" / "backend_daemon"
    identity = _identity(tmp_path)
    identity_path = daemon_root / "molt-backend.dev.alpha.protected.identity.json"
    custody.write_backend_daemon_identity(identity_path, identity)
    sample = _daemon_sample(identity)
    monkeypatch.setattr(process_model, "pid_alive", lambda pid: pid == identity.pid)
    monkeypatch.setattr(custody, "_load_memory_guard_module", lambda: memory_guard)
    monkeypatch.setattr(
        memory_guard, "sample_processes", lambda: {identity.pid: sample}
    )
    monkeypatch.setattr(
        memory_guard, "is_host_control_plane_process", lambda _sample: False
    )
    monkeypatch.setattr(
        memory_guard,
        "terminate_verified_pid",
        lambda pid, identity_value, *, sampler, grace: (
            memory_guard.GuardTerminationAction(
                "process",
                pid,
                signal.SIGTERM,
                "SIGTERM",
                "still_live",
            ),
            memory_guard.GuardTerminationAction(
                "process",
                pid,
                _backend_daemon_force_kill_signal(),
                memory_guard._signal_name(_backend_daemon_force_kill_signal()),
                "skipped_host_control_lineage",
            ),
        ),
    )

    terminated = custody.terminate_backend_daemons_for_session(
        {"MOLT_SESSION_ID": "alpha", "CARGO_TARGET_DIR": str(target)},
        project_root=tmp_path,
    )

    assert terminated == ()
    assert identity_path.exists()


def test_backend_daemon_termination_escalates_only_after_verified_grace(
    tmp_path: Path,
    monkeypatch,
) -> None:
    identity = _identity(tmp_path)
    signals: list[int] = []
    monkeypatch.setattr(process_model, "pid_alive", lambda pid: True)
    _patch_memory_guard_termination(
        monkeypatch,
        samples=lambda: {identity.pid: _daemon_sample(identity)},
        signals=signals,
    )

    assert custody.terminate_backend_daemon_identity(identity, grace=0.01)
    assert signals == [signal.SIGTERM, _backend_daemon_force_kill_signal()]


def test_backend_daemon_termination_escalates_with_sigterm_without_sigkill(
    tmp_path: Path,
    monkeypatch,
) -> None:
    identity = _identity(tmp_path)
    signals: list[int] = []
    monkeypatch.setattr(process_model, "pid_alive", lambda pid: True)
    # The escalation reads the fallback from the custody module that signals.
    monkeypatch.setattr(
        process_custody,
        "fallback_kill_signal",
        lambda: signal.SIGTERM,
    )
    _patch_memory_guard_termination(
        monkeypatch,
        samples=lambda: {identity.pid: _daemon_sample(identity)},
        signals=signals,
    )

    assert custody.terminate_backend_daemon_identity(identity, grace=0.01)
    assert signals == [signal.SIGTERM, signal.SIGTERM]


def test_current_session_backend_daemon_records_filter_by_session(
    tmp_path: Path,
) -> None:
    target = tmp_path / "target"
    daemon_root = target / ".molt_state" / "backend_daemon"
    alpha = _identity(tmp_path, pid=101)
    beta = _identity(tmp_path, pid=202)
    alpha_path = daemon_root / "molt-backend.dev.alpha.one.identity.json"
    beta_path = daemon_root / "molt-backend.dev.beta.one.identity.json"
    custody.write_backend_daemon_identity(alpha_path, alpha)
    custody.write_backend_daemon_identity(beta_path, beta)
    env = {"MOLT_SESSION_ID": "alpha", "CARGO_TARGET_DIR": str(target)}

    records = custody.current_session_backend_daemon_identity_records(
        env,
        project_root=tmp_path,
    )

    assert [record.identity.pid for record in records] == [101]
    assert records[0].path == alpha_path


def test_terminate_backend_daemons_for_session_removes_only_terminated_records(
    tmp_path: Path,
    monkeypatch,
) -> None:
    target = tmp_path / "target"
    daemon_root = target / ".molt_state" / "backend_daemon"
    first = _identity(tmp_path, pid=101)
    second = _identity(tmp_path, pid=202)
    first_path = daemon_root / "molt-backend.dev.alpha.first.identity.json"
    second_path = daemon_root / "molt-backend.dev.alpha.second.identity.json"
    custody.write_backend_daemon_identity(first_path, first)
    custody.write_backend_daemon_identity(second_path, second)
    attempted: list[int] = []

    def fake_terminate(identity, **kwargs):
        del kwargs
        attempted.append(identity.pid)
        return identity.pid == first.pid

    monkeypatch.setattr(custody, "terminate_backend_daemon_identity", fake_terminate)

    terminated = custody.terminate_backend_daemons_for_session(
        {"MOLT_SESSION_ID": "alpha", "CARGO_TARGET_DIR": str(target)},
        project_root=tmp_path,
    )

    assert attempted == [101, 202]
    assert [record.identity.pid for record in terminated] == [101]
    assert not first_path.exists()
    assert second_path.exists()


@pytest.mark.parametrize("raw", [b"\xff", b"[" * 3000 + b"]" * 3000])
def test_identity_reader_rejects_decode_and_recursive_json_without_escape(
    tmp_path, raw
):
    path = tmp_path / "malformed.identity.json"
    path.write_bytes(raw)
    assert custody.read_backend_daemon_identity(path) is None


# The product's daemon probes, run as an installed wheel runs them: with the
# `molt` package and the standard library importable, never the repository's
# `tools`. `-I -S` drops the environment, the working directory and every site
# directory (and the `.pth` files and `sitecustomize` they would load). The
# probe cannot import the tests package, so the hung daemon's source is spliced
# in as a literal.
_INSTALLED_DAEMON_PROBES = (
    r"""
import importlib.util
import json
import os
import subprocess
import sys
import time
from pathlib import Path

source_root, scratch = sys.argv[1], Path(sys.argv[2])
assert "molt" not in sys.modules, "startup imported molt before the probe"
sys.path.insert(0, source_root)
assert importlib.util.find_spec("tools") is None, sys.path

from molt import backend_daemon_custody as custody
from molt import process_model

backend_bin = scratch / "molt-backend"
socket_path = scratch / "daemon.sock"
daemon = subprocess.Popen(
    [
        str(backend_bin),
        "-c",
        """
    + repr("print('ready', flush=True)\n" + HUNG_CHILD_SOURCE)
    + r""",
        "--daemon",
        "--socket",
        str(socket_path),
    ],
    executable=sys.executable,
    stdout=subprocess.PIPE,
)
try:
    # exec can close CPython's error pipe before Linux publishes /proc argv.
    assert daemon.stdout.readline() == b"ready\n"
    identity = custody.backend_daemon_identity_for_pid(
        daemon.pid,
        socket_path=socket_path,
        project_root=scratch,
        cargo_profile="dev-fast",
        slot_digest=None,
        config_digest=None,
        backend_bin=backend_bin,
    )
    verified_live = custody.backend_daemon_identity_is_verified(
        identity, allow_health_probe=False
    )
    daemon.kill()
    deadline = time.monotonic() + 30
    while process_model.pid_alive(daemon.pid):
        assert time.monotonic() < deadline, "the killed daemon stays alive"
        time.sleep(0.01)
    # Exited and not yet reaped: the identity no longer verifies.
    verified_exited = custody.backend_daemon_identity_is_verified(
        identity, allow_health_probe=False
    )
finally:
    daemon.kill()
    daemon.wait()
print(
    json.dumps(
        {
            "self_alive": process_model.pid_alive(os.getpid()),
            "self_argv": custody._process_command(os.getpid()),
            "self_birth": custody.process_started_at_ns(os.getpid()),
            "identity_birth": identity.started_at_ns,
            "identity_command": identity.command,
            "verified_live": verified_live,
            "verified_exited": verified_exited,
            "tools_loaded": sorted(
                name
                for name in sys.modules
                if name == "tools" or name.startswith("tools.")
            ),
        }
    )
)
"""
)


@pytest.mark.skipif(
    os.name != "posix", reason="the backend daemon runs by default on POSIX only"
)
def test_installed_daemon_probes_need_only_the_molt_package(tmp_path: Path) -> None:
    import json
    import sys

    from tests.process_guard_common import run_guarded_test_process

    from molt.python_interpreter import readonly_bytecode_arguments

    source_root = Path(custody.__file__).resolve().parents[1]
    # Isolation ignores PYTHONPYCACHEPREFIX, so the probe takes the image's
    # bytecode arguments; without them it rewrote .pyc files in the source tree.
    bytecode = readonly_bytecode_arguments(Path(sys.prefix))
    result = run_guarded_test_process(
        [
            sys.executable,
            *bytecode,
            "-I",
            "-S",
            "-c",
            _INSTALLED_DAEMON_PROBES,
            str(source_root),
            str(tmp_path),
        ],
        cwd=tmp_path,
        env={**os.environ, "PYTHONPATH": ""},
        timeout=120,
    )
    assert result.returncode == 0, result.stdout + result.stderr
    report = json.loads(result.stdout)
    assert report["self_alive"] is True
    # Native argv keeps its boundaries: the multi-line program is one argument.
    # The guard prepends "-X faulthandler" to a timed Python child so a timeout
    # dumps its stacks (tools/memory_guard.py); nothing else may change.
    argv = report["self_argv"][1:]
    if argv[:2] == ["-X", "faulthandler"]:
        argv = argv[2:]
    assert argv[: 4 + len(bytecode)] == [
        *bytecode,
        "-I",
        "-S",
        "-c",
        _INSTALLED_DAEMON_PROBES,
    ]
    assert report["self_argv"][-1] == str(tmp_path)
    assert type(report["self_birth"]) is int
    assert type(report["identity_birth"]) is int
    assert "--daemon" in report["identity_command"]
    assert report["verified_live"] is True
    assert report["verified_exited"] is False
    assert report["tools_loaded"] == []


@pytest.mark.parametrize("operation", ["verify", "terminate"])
def test_unknown_native_liveness_cannot_verify_or_signal_daemon(
    tmp_path, monkeypatch, operation
):
    from molt import process_model

    identity = _identity(tmp_path)
    monkeypatch.setattr(
        custody, "process_started_at_ns", lambda pid: identity.started_at_ns
    )

    def unknown(pid):
        raise OSError("independent native query unavailable")

    monkeypatch.setattr(process_model, "pid_alive", unknown)
    if operation == "verify":
        assert not custody.backend_daemon_identity_is_verified(
            identity, allow_health_probe=False
        )
    else:
        assert not custody.terminate_backend_daemon_identity(identity)

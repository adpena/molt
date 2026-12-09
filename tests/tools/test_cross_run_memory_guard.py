from __future__ import annotations
import copy
import dataclasses
import json
from datetime import UTC, datetime
import os
import shutil
from tests.process_guard_common import install_module_view, run_custody_subject_process

import subprocess
import sys
from pathlib import Path

import pytest

from tools import cross_run
from tools import trunk_loop


def test_guarded_run_translates_timeout_return_code(monkeypatch) -> None:
    def fake_guarded_completed_process(cmd, **kwargs):
        return subprocess.CompletedProcess(
            cmd,
            cross_run.harness_memory_guard.memory_guard.TIMEOUT_RETURN_CODE,
            stdout="partial",
            stderr="timeout",
        )

    monkeypatch.setattr(
        cross_run.harness_memory_guard,
        "guarded_completed_process",
        fake_guarded_completed_process,
    )

    with pytest.raises(subprocess.TimeoutExpired) as exc_info:
        cross_run._guarded_run(["sleep", "10"], timeout=1)

    assert exc_info.value.cmd == ["sleep", "10"]
    assert exc_info.value.output == "partial"
    assert exc_info.value.stderr == "timeout"


def test_trunk_inventory_admits_only_declared_commands(tmp_path):
    host = trunk_loop.selected_host(
        cross_run.DEFAULT_INVENTORY, "bat00", ["portability.queue.windows"]
    )
    assert host.os == cross_run.HostOS.WINDOWS
    assert host.launcher == cross_run.DetachedLauncher.WINDOWS_CIM
    assert host.checkout == r"C:\Molt\molt-src"
    with pytest.raises(ValueError, match="select unique commands"):
        trunk_loop.selected_host(
            cross_run.DEFAULT_INVENTORY, "bat00", ["portability.guard.windows"]
        )
    mac = trunk_loop.selected_host(
        cross_run.DEFAULT_INVENTORY, "macmini", ["portability.queue.macos"]
    )
    assert mac.launcher == cross_run.DetachedLauncher.POSIX_SESSION
    text = cross_run.DEFAULT_INVENTORY.read_text(encoding="utf-8")
    cellless = tmp_path / "cellless.toml"
    cellless.write_text(
        text.replace(
            'proof_cells = ["portability.cargo-custody.macos", "portability.queue.macos"]',
            "proof_cells = []",
        ),
        encoding="utf-8",
    )
    with pytest.raises(ValueError, match="no admitted"):
        trunk_loop.selected_host(cellless, "macmini", ["portability.queue.macos"])
    gate = trunk_loop.selected_host(
        cross_run.DEFAULT_INVENTORY, "molt-gate", ["portability.queue.linux"]
    )
    assert gate.launcher == cross_run.DetachedLauncher.WSL_SESSION
    inventory = tmp_path / "hosts.toml"
    for old, new in (
        ('launcher = "windows-cim"', 'launcher = "posix-session"'),
        # A guest-side session cannot hold its WSL instance (HF-600 slice 4).
        ('launcher = "wsl-session"', 'launcher = "posix-session"'),
        # The WSL launcher needs a distribution to hold.
        (
            'launcher = "posix-session"\nproof_cells = ["portability.cargo-custody.macos"',
            'launcher = "wsl-session"\nproof_cells = ["portability.cargo-custody.macos"',
        ),
    ):
        assert old in text
        inventory.write_text(text.replace(old, new), encoding="utf-8")
        with pytest.raises(ValueError, match="launcher, OS, shell and WSL"):
            cross_run.parse_inventory(inventory)


@pytest.mark.parametrize(
    "root,checkout,stage",
    [
        (r"E:\Molt", r"E:\Molt\molt-src", r"E:\Molt\scratch"),
        (r"C:\Molt", r"C:\Users\elsewhere", r"C:\Molt\scratch"),
        (r"C:\Molt", r"C:\Molt\molt-src", r"C:\Other\scratch"),
    ],
)
def test_trunk_refuses_noncanonical_source_custody(root, checkout, stage):
    from dataclasses import replace

    host = trunk_loop.selected_host(
        cross_run.DEFAULT_INVENTORY, "bat00", ["portability.queue.windows"]
    )
    with pytest.raises(ValueError, match="custody|requires C:"):
        trunk_loop.host_paths(
            replace(host, custody_root=root, checkout=checkout, remote_dir=stage), "abc"
        )


def test_trunk_windows_launcher_uses_cim_and_preserves_literal_arguments():
    import json

    host = trunk_loop.selected_host(
        cross_run.DEFAULT_INVENTORY, "bat00", ["portability.queue.windows"]
    )
    script = trunk_loop.detached_script(
        host,
        [r"C:\Molt\Python\python.exe", "-c", 'print("hello world")'],
        r"C:\Molt\scratch\owned",
        r"C:\Molt\scratch\trunk-loop\molt-cross-owned",
    )
    assert "Invoke-CimMethod -ClassName Win32_Process -MethodName Create" in script
    assert (
        'CommandLine=\'C:\\Molt\\Python\\python.exe -c "print(\\"hello world\\")"\''
        in script
    )
    assert "CurrentDirectory='C:\\Molt\\scratch\\owned'" in script
    assert "Start-Process" not in script
    # The acknowledgement carries the created process's stored creation stamp.
    assert script.index("ConvertTo-Json") < script.index(
        '-Filter "ProcessId=$probePid"'
    )
    assert "$probePid=[int]($result.ProcessId)" in script
    assert "CreationDate" in script
    assert trunk_loop.acknowledge(json.dumps({"ReturnValue": 0, "ProcessId": 212})) == (
        212,
        None,
    )
    probe = {
        "pid": 212,
        "state": "R",
        "started": "2026-11-04T08:22:00.0000000Z",
        "instance": "",
        "instance_started_at": "2026-11-01T00:00:00Z",
    }
    pid, worker = trunk_loop.acknowledge(
        json.dumps({"ReturnValue": 0, "ProcessId": 212}) + "\r\n" + json.dumps(probe)
    )
    assert (pid, worker.identity) == (212, (212, probe["started"], ""))
    for malformed in ({**probe, "pid": True}, {**probe, "extra": ""}):
        with pytest.raises(ValueError, match="malformed worker identity"):
            trunk_loop.acknowledge(
                json.dumps({"ReturnValue": 0, "ProcessId": 212})
                + "\n"
                + json.dumps(malformed)
            )
    for response in (
        {"ReturnValue": 9, "ProcessId": 0},
        {"ReturnValue": 0, "ProcessId": 0},
        {"ReturnValue": 0, "ProcessId": True},
    ):
        with pytest.raises(ValueError, match="acknowledge"):
            trunk_loop.acknowledge(json.dumps(response))
    assert trunk_loop.ps("x'\ny") == "'x''\ny'"


def test_windows_sftp_source_and_destination_use_forward_slashes(tmp_path, monkeypatch):
    host = trunk_loop.selected_host(
        cross_run.DEFAULT_INVENTORY, "bat00", ["portability.queue.windows"]
    )
    transport = cross_run.SSHTransport(host)
    transport.execution_dir = r"C:\Molt\scratch\owned"
    commands = []

    def execute(argv, **_kwargs):
        commands.append(argv)
        return subprocess.CompletedProcess(argv, 0, stdout="", stderr="")

    monkeypatch.setattr(cross_run, "_guarded_run", execute)
    transport.pull("results.zip", tmp_path / "results.zip")
    bundle = tmp_path / "source.bundle"
    bundle.write_bytes(b"")
    transport.push([bundle])
    assert commands[0][-2] == "adpena@bat00:C:/Molt/scratch/owned/results.zip"
    assert commands[1][-1] == "adpena@bat00:C:/Molt/scratch/owned/"
    assert transport.remote_path("results.zip") == r"C:\Molt\scratch\owned\results.zip"


def _local_probe(pid: int) -> trunk_loop.ProcessProbe:
    """Run the native macOS identity probe for a local pid."""
    from tests.process_guard_common import check_output_custody_subject_process

    return trunk_loop.ProcessProbe.parse(
        check_output_custody_subject_process(
            [
                "/bin/sh",
                "-c",
                f"set -eu\n{trunk_loop.macos_probe()}molt_probe {pid}",
            ],
            text=True,
        )
    )


@pytest.mark.skipif(__import__("os").name == "nt", reason="POSIX launcher contract")
def test_trunk_posix_child_outlives_launcher_and_owns_new_session(tmp_path):
    import json
    import os
    import sys
    import time

    host = cross_run.Host(
        name="local",
        target="aarch64-apple-darwin",
        transport="ssh",
        os=cross_run.HostOS.MACOS,
        launcher=cross_run.DetachedLauncher.POSIX_SESSION,
        custody_root=str(tmp_path / "host"),
    )
    # The host's pinned uv, where provisioning places it.
    pinned = Path(trunk_loop.host_uv(host))
    pinned.parent.mkdir(parents=True)
    pinned.symlink_to(shutil.which("uv"))
    (tmp_path / "pyproject.toml").write_text(
        '[project]\nname="detached-probe"\nversion="0.0.0"\nrequires-python=">=3.12"\n',
        encoding="utf-8",
    )
    # Exercise the real uv wrapper without borrowing or resynchronizing the
    # pytest process's immutable development image.
    env = dict(os.environ)
    env.update(
        UV_PROJECT_ENVIRONMENT=str(tmp_path / "environment"),
        UV_PYTHON=sys.executable,
        UV_PYTHON_DOWNLOADS="never",
        UV_OFFLINE="1",
    )
    locked = cross_run._guarded_run(
        ["uv", "lock", "--project", str(tmp_path)], env=env, timeout=60
    )
    assert locked.returncode == 0, locked.stderr
    ready, release, complete = [
        tmp_path / name for name in ("ready", "release", "complete")
    ]
    child = """import json,os,pathlib,sys,time
r,g,c=map(pathlib.Path,sys.argv[1:])
def publish(path,value):
    stage=path.with_suffix('.tmp')
    stage.write_text(value)
    stage.replace(path)
publish(r,json.dumps({'pid':os.getpid(),'session':os.getsid(0)}))
deadline=time.monotonic()+15
while not g.exists() and time.monotonic()<deadline:time.sleep(.01)
if g.exists():publish(c,'completed after launcher exit')
"""
    script = trunk_loop.detached_script(
        host,
        trunk_loop.uv_python(
            str(pinned), "-c", child, str(ready), str(release), str(complete)
        ),
        str(tmp_path),
        str(tmp_path),
    )
    launcher = subprocess.run(
        ["/bin/sh", "-c", script], capture_output=True, encoding="utf-8", env=env
    )
    assert launcher.returncode == 0, launcher.stderr
    pid, worker = trunk_loop.acknowledge(launcher.stdout)
    assert worker is not None and worker.pid == pid
    from molt.process_model import pid_alive

    def probe():
        return _local_probe(pid)

    # The detached child's liveness is the progress signal; the harness's
    # per-test timeout owns hang detection, so load cannot fail a slow start.
    while not ready.exists() and pid_alive(pid):
        time.sleep(0.01)
    try:
        observed = json.loads(ready.read_text(encoding="utf-8"))
        assert observed["pid"] > 0
        assert observed["session"] == pid
        assert pid != os.getsid(0)
        # The OS-stored start stamp, not the pid alone, names the live worker.
        assert worker.identity is not None
        assert probe().identity == worker.identity
    finally:
        release.write_text("parent already exited", encoding="utf-8")
    while not complete.exists() and pid_alive(pid):
        time.sleep(0.01)
    assert complete.read_text(encoding="utf-8") == "completed after launcher exit"
    while pid_alive(pid):
        time.sleep(0.01)
    assert probe().identity is None


def test_trunk_seed_inputs_reuses_content_addressed_archives(tmp_path, monkeypatch):
    import hashlib
    from molt import dx, tool_releases

    payload = b"independent pinned bytes"
    seed = tmp_path / "source"
    seed.write_bytes(payload)
    sha = hashlib.sha256(payload).hexdigest()
    asset = {
        "url": "https://github.com/example/tool/releases/download/v1/tool.zip",
        "size": len(payload),
        "sha256": sha,
    }
    monkeypatch.setattr(
        dx, "canonical_toolchain_root", lambda *_a, **_k: tmp_path / "cache"
    )
    actual = tool_releases.provision_archive
    monkeypatch.setattr(
        tool_releases, "provision_archive", lambda **args: actual(**args, source=seed)
    )
    monkeypatch.setattr(
        tool_releases.urllib.request,
        "build_opener",
        lambda *_: pytest.fail("seed path opened network"),
    )
    copied = []

    class Transfer:
        def push(self, paths):
            copied.extend((path.name, path.read_bytes()) for path in paths)

    local = tmp_path / "stage"
    local.mkdir()
    seeds = trunk_loop.seed_inputs(
        {
            "releases": {
                "first": {"asset": asset, "installed": False},
                "second": {"asset": asset, "installed": False},
                "resident": {"asset": {**asset, "sha256": "0" * 64}, "installed": True},
                # uv must never reach the archive provisioner, even when the
                # selected proof policy includes it in the toolchain closure.
                "uv": {},
            }
        },
        Transfer(),
        local,
    )
    assert copied == [(sha + ".archive", payload)]
    assert [item["file"] for item in seeds] == [
        sha + ".archive",
        sha + ".archive",
        None,
    ]
    assert (
        tmp_path
        / "cache/toolchains/downloads/sha256"
        / sha
        / str(len(payload))
        / "tool.zip"
    ).read_bytes() == payload


@pytest.mark.parametrize(
    ("interruption", "landing"),
    [("transport", False), ("publication", False), ("publication", True)],
)
def test_trunk_collect_recovers_interrupted_transfer_and_preserves_evidence(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    interruption: str,
    landing: bool,
) -> None:
    import hashlib
    import io
    import json
    import zipfile

    commit, run_id = "1" * 40, "owned-run"
    record_path = tmp_path / commit / "host/runs" / run_id / "run.json"
    record_path.parent.mkdir(parents=True)
    worker = {
        "pid": 592,
        "state": "S",
        "started": "100",
        "instance": "boot/1",
        "instance_started_at": "2026-11-04T08:20:00Z",
    }
    record = {
        "schema": trunk_loop.SCHEMA,
        "commit": commit,
        "run_id": run_id,
        "cells": ["cell"],
        "state": "launched",
        "launcher_pid": 592,
        "worker": worker,
    }
    if landing:
        record["landing"] = {}
        monkeypatch.setattr(
            trunk_loop,
            "retire_remote_run",
            lambda *_a, **_k: pytest.fail(
                "landing collection waited for remote retirement"
            ),
        )
    record_path.write_text(json.dumps(record), encoding="utf-8")
    output = io.BytesIO()
    with zipfile.ZipFile(output, "w") as archive:
        archive.writestr(
            "cell/receipt.json",
            json.dumps({"source_commit": commit, "source_tree_state": "clean"}),
        )
        archive.writestr("cell/run.log", b"retained original bytes\r\n")
    payload = output.getvalue()
    terminal = {
        "commit": commit,
        "run_id": run_id,
        "status": "failure",
        "cells": [{"id": "cell", "receipt": True}],
        "archive_sha256": hashlib.sha256(payload).hexdigest(),
    }

    class Transport:
        calls = 0

        def remote_path(self, name):
            return "/owned/" + name

        def shell_command(self, _script: str, *, timeout: int = 60) -> str:
            # The worker published its receipt and exited: the receipt wins.
            gone = {**worker, "state": "", "started": ""}
            return json.dumps(gone) + "\n" + json.dumps(terminal)

        def pull(self, name, target):
            assert name == "results.zip"
            self.calls += 1
            target.write_bytes(
                payload[:10]
                if self.calls == 1 and interruption == "transport"
                else payload
            )
            if self.calls == 1 and interruption == "transport":
                raise OSError("connection interrupted")

    transport = Transport()
    host = cross_run.Host(name="host", target="aarch64-apple-darwin", transport="ssh")
    monkeypatch.setattr(
        trunk_loop, "transfer_for_record", lambda _record: (host, transport)
    )
    from molt import file_publication

    actual_publish = file_publication.atomic_write_bytes
    publication_failed = False

    def publish(path, payload, **kwargs):
        nonlocal publication_failed
        if (
            interruption == "publication"
            and path.name == "run.log"
            and not publication_failed
        ):
            publication_failed = True
            raise OSError("publication interrupted")
        return actual_publish(path, payload, **kwargs)

    monkeypatch.setattr(file_publication, "atomic_write_bytes", publish)
    if landing:
        with trunk_loop.collector_lease(record_path):
            with pytest.raises(
                RuntimeError, match="another process holds collector.lock"
            ):
                trunk_loop.collect(record_path, wait=False)
    with pytest.raises(OSError, match="interrupted"):
        trunk_loop.collect(record_path, wait=False)
    assert (record_path.parent / "results.zip").exists() == (
        interruption == "publication"
    )
    assert not (tmp_path / commit / "host/cell" / run_id / "run.log").exists()
    assert trunk_loop.collect(record_path, wait=False) == 1
    evidence = tmp_path / commit / "host/cell" / run_id / "run.log"
    assert evidence.read_bytes() == b"retained original bytes\r\n"
    assert json.loads(record_path.read_text(encoding="utf-8"))["state"] == "collected"
    if landing:
        with trunk_loop.collector_lease(record_path):
            assert trunk_loop.collect(record_path, wait=False) == 1
            with pytest.raises(
                RuntimeError, match="another process holds collector.lock"
            ):
                trunk_loop.retire_record(record_path)
    assert transport.calls == (2 if interruption == "transport" else 1)


def _wsl_gate():
    return trunk_loop.selected_host(
        cross_run.DEFAULT_INVENTORY, "molt-gate", ["portability.queue.linux"]
    )


def test_wsl_launcher_holds_one_wsl_client_for_the_worker_lifetime():
    """WSL 3.0.3 keeps an instance only while a wsl.exe client is registered."""
    import shlex

    host = _wsl_gate()
    stage = "/home/adpena/Molt/scratch/trunk-loop/molt-cross-" + "a" * 32
    argv = trunk_loop.uv_python(
        trunk_loop.host_uv(host), "/w/tools/trunk_loop.py", "_worker", "--record", "r"
    )
    script = trunk_loop.detached_script(host, argv, "/w", stage)
    # CIM creates the client outside the SSH job; --exec runs no Windows-quoted
    # shell, and the launch script itself crosses only as a stage file.
    assert (
        "-Arguments @{CommandLine='wsl.exe -d molt-gate --exec /bin/sh "
        + stage
        + "/launch.sh'}"
    ) in script
    assert " run --locked" not in script and "_worker" not in script
    # The client is observed before the identity: no identity after its exit
    # means none will come, so the launcher never waits on a dead client.
    loop = script[script.index("do {") :]
    assert loop.index("Get-Process -Id $result.ProcessId") < loop.index("test -s")
    assert loop.endswith("} while ($alive)")
    for forbidden in ("--shutdown", "--terminate", "MoltCodonUbuntu", ".wslconfig"):
        assert forbidden not in script
    launch = trunk_loop.wsl_launch_script(host, argv, "/w", stage)
    assert "loginctl show-user" in launch
    *shell, body = shlex.split(launch[launch.index("exec systemd-run") :])
    assert shell[:2] == ["exec", "systemd-run"] and "--wait" in shell
    assert "--expand-environment=no" in shell
    assert "--property=ExitType=main" in shell
    assert "--property=KillMode=control-group" in shell
    assert "--property=RuntimeMaxSec=43200s" in shell
    assert "--property=FileDescriptorStoreMax=1" in shell
    assert body.startswith("set -eu\nexec </dev/null >>")
    assert body.rstrip().endswith("exec " + shlex.join(argv))
    assert body.index('"$$" >') < body.index("exec " + argv[0])
    assert "/proc/" not in body
    # The worker resolves the host's pinned uv first, never the user's own.
    assert ".local" not in launch
    assert "export PATH=" + str(Path(argv[0]).parent) + ':"$HOME/.cargo/bin' in body
    for unsafe in ("/home/a b", "/home/a'b"):
        with pytest.raises(ValueError, match="need no quoting"):
            trunk_loop.detached_script(host, argv, "/w", unsafe)


@pytest.mark.skipif(os.name == "nt", reason="POSIX launch script execution")
def test_wsl_launch_script_acknowledges_its_worker_then_execs_it(
    tmp_path: Path,
) -> None:
    """The service acknowledges its own worker without a start stamp."""
    import shlex
    import sys
    import time

    host = _wsl_gate()
    stage = tmp_path / ("molt-cross-" + "0" * 32)
    stage.mkdir()
    release = tmp_path / "release"
    child = (
        "import os,pathlib,sys,time\n"
        "print('worker', os.getpid(), repr(sys.stdin.read()), flush=True)\n"
        "while not pathlib.Path(sys.argv[1]).exists(): time.sleep(0.01)\n"
    )
    service = shlex.split(
        trunk_loop.wsl_launch_script(
            host, [sys.executable, "-c", child, str(release)], str(tmp_path), str(stage)
        )
    )

    from tests.process_guard_common import (
        close_owned_test_process,
        start_owned_test_process,
    )

    root = start_owned_test_process(service[-3:], stdin=subprocess.PIPE)
    try:
        identity_path = stage / "worker.identity"
        log = stage / "worker.log"
        while root.poll() is None and not (
            identity_path.exists() and b"worker" in log.read_bytes()
        ):
            time.sleep(0.01)
        acknowledgement = trunk_loop.acknowledge(
            identity_path.read_text(encoding="utf-8")
        )
        assert acknowledgement == (root.pid, None)
        assert log.read_text(encoding="utf-8") == f"worker {root.pid} ''\n"
        assert not (stage / "worker.identity.partial").exists()
    finally:
        release.write_text("done", encoding="utf-8")
        try:
            root.wait(timeout=60)
        finally:
            close_owned_test_process(root)
    assert root.returncode == 0


def _launched_record(tmp_path, *, worker=True):
    record_path = tmp_path / "runs" / "owned-run" / "run.json"
    record_path.parent.mkdir(parents=True)
    record = {
        "schema": trunk_loop.SCHEMA,
        "commit": "1" * 40,
        "run_id": "owned-run",
        "cells": ["portability.queue.linux"],
        "stage": "/home/adpena/Molt/scratch/trunk-loop/molt-cross-" + "a" * 32,
        "state": "launched",
        "launcher_pid": 7804,
        "worker": {
            "pid": 592,
            "state": "S",
            "started": "5639846",
            "instance": "boot/5639415",
            "instance_started_at": "2026-11-04T08:20:00Z",
        }
        if worker
        else None,
    }
    record_path.write_text(json.dumps(record), encoding="utf-8")
    return record_path, record


class _ObservedTransport:
    """Answers each collector round trip with the next scripted observation."""

    def __init__(self, observations):
        self.observations = list(observations)
        self.scripts = []
        self.pulled = []

    def remote_path(self, name):
        return "/home/adpena/Molt/scratch/trunk-loop/molt-cross-owned/" + name

    def shell_command(self, script: str, *, timeout: int = 60) -> str:
        self.scripts.append(script)
        probe, terminal = self.observations.pop(0)
        return probe + ("\n" + json.dumps(terminal) if terminal else "")

    def pull(self, name, target):
        self.pulled.append(name)
        target.write_bytes(b"uv sync finished\n")


@pytest.mark.parametrize("state", ["inactive", "failed"])
def test_collect_records_the_service_closure_without_a_pid_snapshot(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, state: str
) -> None:
    record_path, record = _launched_record(tmp_path)
    transport = _ObservedTransport([(state, None)])
    monkeypatch.setattr(
        trunk_loop, "transfer_for_record", lambda _record: (_wsl_gate(), transport)
    )
    unit = trunk_loop.farm_service(record["stage"])
    with pytest.raises(trunk_loop.WorkerVanished, match=f"service {unit} exited"):
        trunk_loop.collect(record_path)
    assert transport.pulled == ["worker.log"]
    assert (record_path.parent / "worker.log").read_bytes() == b"uv sync finished\n"
    saved = json.loads(record_path.read_text(encoding="utf-8"))
    assert saved["state"] == "vanished"
    assert saved["vanished"]["reason"] == f"service {unit} exited"
    assert saved["vanished"]["current"] is None
    (script,) = transport.scripts
    assert f"systemctl --user show --property=ActiveState --value -- {unit}" in script
    assert "molt_probe" not in script


def test_collect_fails_at_once_when_the_worker_never_published_identity(
    tmp_path, monkeypatch
):
    record_path, _record = _launched_record(tmp_path, worker=False)
    transport = _ObservedTransport([("inactive", None)])
    monkeypatch.setattr(
        trunk_loop, "transfer_for_record", lambda _record: (_wsl_gate(), transport)
    )
    with pytest.raises(
        trunk_loop.WorkerVanished, match="worker 7804 .*service .* exited"
    ):
        trunk_loop.collect(record_path)
    assert "molt_probe" not in transport.scripts[0]


def test_collect_refuses_an_unacknowledged_launch_without_waiting(
    tmp_path, monkeypatch
):
    record_path, record = _launched_record(tmp_path, worker=False)
    del record["launcher_pid"], record["worker"]
    record["state"] = "preparing"
    record_path.write_text(json.dumps(record), encoding="utf-8")
    transport = _ObservedTransport([("inactive", None)])
    monkeypatch.setattr(
        trunk_loop, "transfer_for_record", lambda _record: (_wsl_gate(), transport)
    )
    with pytest.raises(RuntimeError, match="never acknowledged"):
        trunk_loop.collect(record_path)
    assert json.loads(record_path.read_text(encoding="utf-8"))["state"] == "preparing"


def test_collect_waits_only_while_the_farm_service_is_active(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    record_path, record = _launched_record(tmp_path)
    transport = _ObservedTransport([("active", None), ("active", None)])
    monkeypatch.setattr(
        trunk_loop, "transfer_for_record", lambda _record: (_wsl_gate(), transport)
    )
    # A live worker with no receipt is unknown, never success or failure.
    assert trunk_loop.collect(record_path, wait=False) == 3
    import time

    slept = []
    install_module_view(monkeypatch, "time", time, trunk_loop, sleep=slept.append)
    # The worker exits after publishing; the receipt then wins over its absence.
    transport.observations.append(("terminal", {"commit": "different"}))
    with pytest.raises(ValueError, match="does not bind this run"):
        trunk_loop.collect(record_path)
    # The wait is on the host, a second at a time; the collector never sleeps.
    assert slept == []
    assert 'test "$waited" -ge 0' in transport.scripts[0]
    assert f'test "$waited" -ge {trunk_loop.REMOTE_WAIT_S}' in transport.scripts[-1]
    assert all("kill -0" not in script for script in transport.scripts)
    assert json.loads(record_path.read_text(encoding="utf-8"))["state"] == "launched"


def test_trunk_timing_stream_records_one_observer_per_xdist_test(tmp_path, monkeypatch):
    import json
    import os
    from types import SimpleNamespace

    plugin = {}
    exec(compile(trunk_loop.TIMINGS_PLUGIN, "trunk_timings.py", "exec"), plugin)

    def config(worker=False):
        c = SimpleNamespace(
            getoption=lambda _: str(tmp_path), option=SimpleNamespace(numprocesses=4)
        )
        if worker:
            c.workerinput = {"workerid": "gw0"}
        return c

    report = SimpleNamespace(nodeid="file.py::test_contract", when="call", duration=2.5)
    monkeypatch.setenv("PYTEST_ADDOPTS", "-p trunk_timings")
    plugin["pytest_configure"](config())
    plugin["pytest_runtest_logreport"](report)
    assert not list(tmp_path.iterdir())
    # The controller keeps the options for its xdist workers ...
    assert os.environ["PYTEST_ADDOPTS"] == "-p trunk_timings"
    plugin["pytest_configure"](config(worker=True))
    # ... and the process that runs tests drops them, so a test that launches
    # pytest does not inherit this run's plugin and report options.
    assert "PYTEST_ADDOPTS" not in os.environ
    plugin["pytest_runtest_logreport"](report)
    paths = list(tmp_path.iterdir())
    assert len(paths) == 1
    assert json.loads(paths[0].read_text(encoding="utf-8")) == {
        "nodeid": "file.py::test_contract",
        "phase": "call",
        "duration_seconds": 2.5,
    }


def test_trunk_fixture_roots_are_explicit_disjoint_and_physically_admitted(tmp_path):
    import json
    from molt.durable_file_identity import DurableFileIdentity, file_identity

    nonce = "abcde12345" * 3 + "ab"
    record = {
        "nonce": nonce,
        "run_id": "owned-run",
        "host": {
            "proof_cargo_output_root": str(tmp_path / "cargo"),
            "proof_metadata_root": str(tmp_path / "metadata"),
        },
    }
    env = {
        "MOLT_PROOF_TEST_CARGO_OUTPUT_ROOT": "/foreign",
        "MOLT_PROOF_TEST_METADATA_ROOT": "/foreign",
    }
    legacy_records = []
    for selected in record["host"].values():
        legacy = Path(selected) / nonce[:16] / "trunk-owner.json"
        legacy.parent.mkdir(parents=True)
        legacy.write_bytes(b"preserved v1 owner")
        legacy_records.append(legacy)
    declarations = trunk_loop.fixture_roots(record, env)
    assert set(declarations) == {"proof_cargo_output_root", "proof_metadata_root"}
    for field, variable in (
        ("proof_cargo_output_root", "MOLT_PROOF_TEST_CARGO_OUTPUT_ROOT"),
        ("proof_metadata_root", "MOLT_PROOF_TEST_METADATA_ROOT"),
    ):
        path = Path(env[variable])
        assert path == Path(record["host"][field]) / "v2" / nonce[:16]
        declaration = declarations[field]
        metadata = path.stat()
        assert declaration["path"] == str(path)
        assert DurableFileIdentity.from_payload(
            declaration["identity"]
        ) == file_identity(path, expected=metadata)
        owner = json.loads((path / "trunk-owner.json").read_text(encoding="utf-8"))
        assert owner["run_id"] == "owned-run"
        assert owner["nonce"] == nonce
        assert owner["root"] == declaration
    assert all(path.read_bytes() == b"preserved v1 owner" for path in legacy_records)
    with pytest.raises(FileExistsError):
        trunk_loop.fixture_roots(record, env)


@pytest.mark.parametrize(
    "replacement", ["", r"E:\Molt\fixtures", r"C:\Molt\trunk-cargo"]
)
def test_trunk_refuses_missing_escaped_or_overlapping_fixture_roots(
    tmp_path, replacement
):
    inventory = tmp_path / "hosts.toml"
    text = cross_run.DEFAULT_INVENTORY.read_text(encoding="utf-8")
    text = text.replace(
        "proof_metadata_root = 'C:\\Molt\\trunk-metadata'",
        "proof_metadata_root = '" + replacement + "'",
    )
    inventory.write_text(text, encoding="utf-8")
    with pytest.raises(ValueError, match="fixture roots"):
        trunk_loop.selected_host(inventory, "bat00", ["portability.queue.windows"])


def test_local_expected_uses_memory_guard(monkeypatch) -> None:
    captured: dict[str, object] = {}

    def fake_guarded_completed_process(cmd, **kwargs):
        captured["cmd"] = cmd
        captured["kwargs"] = kwargs
        return subprocess.CompletedProcess(cmd, 0, stdout="ok\n", stderr="")

    monkeypatch.setattr(
        cross_run.harness_memory_guard,
        "guarded_completed_process",
        fake_guarded_completed_process,
    )

    assert (
        cross_run._local_expected(cross_run.Case("sample", "print('ok')\n")) == "ok\n"
    )
    assert captured["cmd"] == [cross_run.sys.executable, "-c", "print('ok')\n"]
    assert captured["kwargs"]["prefix"] == "MOLT_CROSS"
    assert captured["kwargs"]["timeout"] == 15


def test_local_compile_uses_memory_guard(monkeypatch, tmp_path: Path) -> None:
    captured: dict[str, object] = {}
    monkeypatch.setattr(cross_run, "_HOST_TRIPLE", "aarch64-apple-darwin")

    def fake_guarded_completed_process(cmd, **kwargs):
        captured["cmd"] = cmd
        captured["kwargs"] = kwargs
        out_dir = Path(cmd[cmd.index("--out-dir") + 1])
        binary = out_dir / "sample_molt"
        binary.write_text("#!/bin/sh\n", encoding="utf-8")
        return subprocess.CompletedProcess(cmd, 0, stdout="build ok", stderr="")

    monkeypatch.setattr(
        cross_run.harness_memory_guard,
        "guarded_completed_process",
        fake_guarded_completed_process,
    )

    binary, log = cross_run._local_compile(
        cross_run.Case("sample", "print('ok')\n"),
        "aarch64-apple-darwin",
        tmp_path,
        verbose=False,
    )

    assert binary is not None
    assert binary.name == "sample_molt"
    assert "exit=0" in log
    assert captured["cmd"][:3] == [
        cross_run._python_for_build(),
        "-m",
        "molt.cli",
    ]
    assert captured["kwargs"]["prefix"] == "MOLT_CROSS"
    assert captured["kwargs"]["cwd"] == str(cross_run.REPO)
    assert captured["kwargs"]["timeout"] == 600


def test_ssh_transport_uses_memory_guard(monkeypatch, tmp_path) -> None:
    calls: list[list[str]] = []
    host = cross_run.Host(
        name="host",
        target="aarch64-unknown-linux-gnu",
        transport="ssh",
        hostname="example.test",
        user="molt",
    )
    transport = cross_run.SSHTransport(host)

    def fake_guarded_completed_process(cmd, **kwargs):
        calls.append(cmd)
        assert kwargs["prefix"] == "MOLT_CROSS"
        return subprocess.CompletedProcess(cmd, 0, stdout="remote\n", stderr="")

    monkeypatch.setattr(
        cross_run.harness_memory_guard,
        "guarded_completed_process",
        fake_guarded_completed_process,
    )

    transport.prepare()
    binary = tmp_path / "binary"
    binary.write_bytes(b"payload")
    transport.push([binary])
    code, stdout, stderr = transport.run([transport.remote_path("binary")], timeout=7)

    assert code == 0
    assert stdout == "remote\n"
    assert stderr == ""
    assert calls[0][0] == "ssh"
    assert calls[1][0] == "scp"
    assert calls[1][-1] == f"molt@example.test:{transport.execution_dir}/"
    assert calls[2][0] == "ssh"
    assert transport.remote_path("binary") in calls[2][-1]


class _DockerDaemon:
    """Stateful independent daemon: killing a client does NOT stop its container."""

    identifier = "b" * 64
    sibling = "c" * 64

    def __init__(self, phase="normal"):
        self.phase = phase
        self.calls = []
        self.containers = {self.sibling: {"sentinel": "untouched"}}
        self.inspect_count = 0
        self.delayed = None
        self.bind_source = None

    def execute(self, command, **kwargs):
        self.calls.append(command)
        assert kwargs["timeout"] > 0
        if command[:2] == ["image", "inspect"]:
            return subprocess.CompletedProcess(command, 0, "[]", "")
        assert command[0] == "container"
        operation = command[1]
        if operation == "create":
            assert "--pull=never" in command
            assert "--rm" not in command
            if self.phase == "create-before":
                raise subprocess.TimeoutExpired(command, kwargs["timeout"])
            self.name = command[command.index("--name") + 1]
            key, nonce = command[command.index("--label") + 1].split("=", 1)
            self.containers[self.identifier] = {
                "Id": self.identifier,
                "Name": "/" + self.name,
                "Config": {"Labels": {key: nonce}},
                "State": {
                    "Running": False,
                    "Pid": 0,
                    "ExitCode": 0,
                    "OOMKilled": False,
                },
            }
            if self.phase == "create-delayed":
                self.delayed = self.containers.pop(self.identifier)
                self.bind_source = Path(
                    command[command.index("-v") + 1].rsplit(":", 1)[0]
                )
                raise subprocess.TimeoutExpired(command, kwargs["timeout"])
            if self.phase == "create-after":
                raise subprocess.TimeoutExpired(command, kwargs["timeout"])
            output = "bad ack" if self.phase == "create-ack" else self.identifier
        elif operation == "ls":
            assert command[command.index("--filter") + 1].startswith("name=molt-run-")
            assert command[-1].startswith("label=org.molt.release-custody=")
            # A foreign container exists throughout; the exact filter excludes it.
            output = self.identifier if self.identifier in self.containers else ""
        elif operation == "inspect":
            assert command[2] == self.identifier
            self.inspect_count += 1
            if self.phase == "inspect-before" and self.inspect_count == 1:
                raise RuntimeError("inspect failed")
            value = copy.deepcopy(self.containers[self.identifier])
            if self.phase == "owner" and self.inspect_count > 1:
                value["Config"]["Labels"]["org.molt.release-custody"] = "foreign"
            output = json.dumps([value])
        elif operation == "start":
            assert command[2:] == ["--attach", self.identifier]
            assert kwargs["timeout"] == 9
            state = self.containers[self.identifier]["State"]
            state.update(Running=True, Pid=123)
            if self.phase in {"start-timeout", "kill", "pid", "remove"}:
                raise subprocess.TimeoutExpired(command, kwargs["timeout"])
            if self.phase == "cancel":
                raise KeyboardInterrupt("cancelled")
            state.update(Running=False, Pid=0)
            return subprocess.CompletedProcess(
                command, 7 if self.phase == "exit" else 0, "ok\n", ""
            )
        elif operation == "kill":
            assert command[2] == self.identifier
            if self.phase == "kill":
                raise RuntimeError("kill failed")
            self.containers[self.identifier]["State"].update(
                Running=False, Pid=99 if self.phase == "pid" else 0
            )
            output = self.identifier
        elif operation == "rm":
            assert command[2] == self.identifier
            state = self.containers[self.identifier]["State"]
            assert state["Running"] is False and state["Pid"] == 0
            if self.phase == "remove":
                raise RuntimeError("remove failed")
            del self.containers[self.identifier]
            output = self.identifier
        else:
            raise AssertionError(command)
        return subprocess.CompletedProcess(command, 0, output, "")

    def guarded(self, command, **kwargs):
        assert command[0] == "docker"
        assert kwargs["prefix"] == "MOLT_CROSS"
        return self.execute(command[1:], **kwargs)


def _docker_transport(monkeypatch, tmp_path, phase):
    daemon = _DockerDaemon(phase)
    monkeypatch.setattr(
        cross_run.harness_memory_guard, "guarded_completed_process", daemon.guarded
    )
    transport = cross_run.DockerTransport(
        cross_run.Host(
            name="docker",
            target="x86_64-unknown-linux-gnu",
            transport="docker",
            container="example@sha256:" + "a" * 64,
            remote_dir="/work",
        )
    )
    stage = tmp_path / "owned-stage"
    stage.mkdir()
    (stage / "payload").write_bytes(b"binary")
    (tmp_path / "sibling").write_bytes(b"sentinel")
    transport._stage = stage
    return transport, daemon, stage


@pytest.mark.parametrize(
    "phase",
    [
        "normal",
        "exit",
        "create-before",
        "create-delayed",
        "create-after",
        "create-ack",
        "inspect-before",
        "start-timeout",
        "cancel",
        "owner",
        "kill",
        "pid",
        "remove",
    ],
)
def test_docker_client_failure_cannot_retire_a_live_bind_source(
    monkeypatch, tmp_path, phase
):
    transport, daemon, stage = _docker_transport(monkeypatch, tmp_path, phase)
    if phase in {"normal", "exit"}:
        code, stdout, stderr = transport.run(
            [transport.remote_path("payload")], timeout=9
        )
        assert (code, stdout, stderr) == (7 if phase == "exit" else 0, "ok\n", "")
    else:
        expected = {
            "create-before": ExceptionGroup,
            "create-delayed": ExceptionGroup,
            "create-after": subprocess.TimeoutExpired,
            "create-ack": ValueError,
            "inspect-before": RuntimeError,
            "start-timeout": subprocess.TimeoutExpired,
            "cancel": KeyboardInterrupt,
            "owner": ValueError,
            "kill": ExceptionGroup,
            "pid": ExceptionGroup,
            "remove": ExceptionGroup,
        }[phase]
        with pytest.raises(expected) as error:
            transport.run([transport.remote_path("payload")], timeout=9)
        if phase in {"create-before", "create-delayed", "kill", "pid", "remove"}:
            assert isinstance(error.value.exceptions[0], subprocess.TimeoutExpired)
            assert len(error.value.exceptions) == 2
        if phase in {"create-before", "create-delayed"}:
            assert "creation outcome unknown" in str(error.value.exceptions[1])
    if phase in {"create-before", "create-delayed", "owner", "kill", "pid", "remove"}:
        with pytest.raises(RuntimeError, match="retirement unproved"):
            transport.cleanup()
        assert (stage / "payload").read_bytes() == b"binary"
        if phase == "create-delayed":
            # The daemon finishes AFTER the empty recovery query. A no-match
            # was not terminal evidence: the late mount must retain its source.
            assert daemon.identifier not in daemon.containers
            assert daemon.bind_source == stage and daemon.bind_source.exists()
            daemon.containers[daemon.identifier] = daemon.delayed
        assert (daemon.identifier in daemon.containers) is (phase != "create-before")
        calls = list(daemon.calls)
        with pytest.raises(RuntimeError, match="Earlier Docker"):
            transport.run(["/work/payload"], timeout=9)
        assert daemon.calls == calls
    else:
        assert daemon.identifier not in daemon.containers
        transport.cleanup()
        assert not stage.exists()
    assert daemon.containers[daemon.sibling] == {"sentinel": "untouched"}
    assert (tmp_path / "sibling").read_bytes() == b"sentinel"
    starts = [c for c in daemon.calls if c[:2] == ["container", "start"]]
    if starts:
        assert starts == [["container", "start", "--attach", daemon.identifier]]


def test_sealed_configuration_failure_retires_only_owned_systemd_unit(
    monkeypatch, tmp_path
):
    from tests.tools.test_release_sealed_replay import (
        _systemd_observation,
        _typed_observation,
    )

    nonce, root, command, interfaces = _systemd_observation()
    interfaces["Service"]["PrivateNetwork"] = False
    raw = _typed_observation(interfaces)
    transport = cross_run.SealedRootTransport()
    transport._root = root
    transport._files = []
    transport._execution = cross_run.SEALED_REPLAY_EXECUTION
    transport._provider_identity = {}
    transport._evidence = tmp_path
    monkeypatch.setattr(cross_run, "_sealed_owned_root", lambda root: [])
    monkeypatch.setattr(transport, "_provider", lambda: {})
    monkeypatch.setattr(cross_run.secrets, "token_hex", lambda size: nonce)
    monkeypatch.setattr(
        transport, "_show", lambda unit: (raw, cross_run.parse_systemd_observation(raw))
    )
    calls = []
    stopped = False

    def control(args, **kwargs):
        nonlocal stopped
        calls.append(args)
        if args[1:3] == ["stop", "--"]:
            stopped = True
        return subprocess.CompletedProcess(
            args, 0, "not-found\n" if stopped else "loaded\n", ""
        )

    # stop stdout is empty, while its following LoadState observation is absent.
    def dispatch(args, **kwargs):
        result = control(args, **kwargs)
        if args[1:3] == ["stop", "--"]:
            result.stdout = ""
        return result

    monkeypatch.setattr(transport, "_control", dispatch)

    def guarded(args, **kwargs):
        kwargs["stdout_capture_path"].write_bytes(b"")
        kwargs["stderr_capture_path"].write_bytes(b"")
        return subprocess.CompletedProcess(args, 0, "", "")

    monkeypatch.setattr(cross_run, "_guarded_run", guarded)
    with pytest.raises(ValueError, match="PrivateNetwork"):
        transport.run_sealed(command, timeout=9)
    assert [args for args in calls if args[1:3] == ["stop", "--"]] == [
        ["/usr/bin/systemctl", "stop", "--", f"molt-release-{nonce}.service"]
    ]
    assert transport._owned == {} and transport._unresolved == set()


@pytest.mark.parametrize(
    "reference", ["example:latest", "example:stable", "sha256:short"]
)
def test_docker_prepare_rejects_mutable_or_malformed_image_without_pull(
    monkeypatch, reference
):
    install_module_view(
        monkeypatch, "shutil", shutil, cross_run, which=lambda name: "/usr/bin/docker"
    )
    calls = []
    monkeypatch.setattr(cross_run, "_guarded_run", lambda *a, **k: calls.append(a))
    transport = cross_run.DockerTransport(
        cross_run.Host(
            name="test",
            target="x86_64-unknown-linux-gnu",
            transport="docker",
            container=reference,
        )
    )
    with pytest.raises(ValueError, match="immutable image digest"):
        transport.prepare()
    assert calls == []
    assert transport._stage is None and transport._container_pending is False
    transport.cleanup()
    assert calls == []


def test_docker_prepare_missing_pin_never_pulls(monkeypatch):
    install_module_view(
        monkeypatch, "shutil", shutil, cross_run, which=lambda name: "/usr/bin/docker"
    )
    calls = []

    def run(command, **kwargs):
        calls.append(command)
        return subprocess.CompletedProcess(command, 1, "", "absent")

    monkeypatch.setattr(cross_run, "_guarded_run", run)
    reference = "example@sha256:" + "a" * 64
    transport = cross_run.DockerTransport(
        cross_run.Host(
            name="test",
            target="x86_64-unknown-linux-gnu",
            transport="docker",
            container=reference,
        )
    )
    with pytest.raises(RuntimeError, match="no automatic pull"):
        transport.prepare()
    assert calls == [["docker", "image", "inspect", reference]]


def test_external_raw_capture_uses_a_positive_bounded_diagnostic_tail(
    monkeypatch, tmp_path
):
    captured = {}

    def run(command, **kwargs):
        captured.update(kwargs)
        return subprocess.CompletedProcess(command, 0, "tail", "tail")

    monkeypatch.setattr(
        cross_run.harness_memory_guard, "guarded_completed_process", run
    )
    cross_run._guarded_run(
        ["/docker", "start"],
        stdout_capture_path=tmp_path / "stdout",
        stderr_capture_path=tmp_path / "stderr",
        capture_tail_bytes=4096,
    )
    assert captured["capture_tail_bytes"] == 4096
    assert captured["stdout_capture_path"] == tmp_path / "stdout"


@pytest.mark.parametrize(
    "phase", ["normal", "prepare", "copy", "push", "timeout", "cancel"]
)
@pytest.mark.parametrize("keep_remote", [False, True])
def test_host_staging_lifetime_covers_every_setup_exit(
    monkeypatch, tmp_path, phase, keep_remote
):
    host = cross_run.Host("fake", "target", "ssh")
    stage = tmp_path / "remote-child"
    sibling = tmp_path / "sibling"
    sibling.write_bytes(b"sentinel")
    binary = tmp_path / "build-output"
    binary.write_bytes(b"original")
    pushed = []
    events = []

    class Transport:
        def prepare(self):
            stage.mkdir()
            (stage / "owner").write_bytes(b"owned")
            if phase == "prepare":
                raise RuntimeError("prepare broke after allocation")

        def push(self, files):
            pushed.extend(files)
            for path in files:
                assert path.parent != binary.parent
                assert path.name == "sample"
                shutil.copy2(path, stage / path.name)
            if phase == "push":
                raise RuntimeError("push broke")

        def remote_path(self, name):
            return str(stage / name)

        def run(self, argv, *, timeout):
            events.append("run")
            if phase == "timeout":
                raise subprocess.TimeoutExpired(argv, timeout)
            if phase == "cancel":
                raise KeyboardInterrupt("cancelled")
            return 0, "ok\n", ""

        def cleanup(self):
            events.append("cleanup")
            shutil.rmtree(stage)

    monkeypatch.setattr(cross_run, "transport_for", lambda _: Transport())
    if phase == "copy":

        def fail_copy(source, destination):
            Path(destination).write_bytes(b"partial")
            pushed.append(Path(destination))
            raise OSError("copy broke")

        install_module_view(monkeypatch, "shutil", shutil, cross_run, copy2=fail_copy)
    args = (
        host,
        [cross_run.Case("sample", "")],
        {("target", "sample"): (binary, "")},
        {"sample": "ok"},
    )
    if phase == "cancel":
        with pytest.raises(KeyboardInterrupt, match="cancelled"):
            cross_run._run_one_host(*args, keep_remote=keep_remote, verbose=False)
    else:
        result = cross_run._run_one_host(*args, keep_remote=keep_remote, verbose=False)
        assert stage.exists() is keep_remote
        assert result.cleanup_error is None
        assert bool(result.setup_error) == (phase in {"prepare", "copy", "push"})
        assert result.cases[0].status == (
            "SKIP" if result.setup_error else "FAIL" if phase == "timeout" else "PASS"
        )
    assert stage.exists() is keep_remote
    assert events.count("cleanup") == (0 if keep_remote else 1)
    assert all(not path.exists() and not path.parent.exists() for path in pushed)
    assert binary.read_bytes() == b"original"
    assert not (binary.parent / "sample").exists()
    assert sibling.read_bytes() == b"sentinel"


@pytest.mark.parametrize("phase", ["setup", "run", "cancel"])
def test_primary_and_cleanup_failures_remain_distinct(monkeypatch, tmp_path, phase):
    class Transport:
        def prepare(self):
            if phase == "setup":
                raise RuntimeError("primary setup")

        def push(self, files):
            pass

        def remote_path(self, name):
            return name

        def run(self, argv, *, timeout):
            if phase == "cancel":
                raise KeyboardInterrupt("primary cancellation")
            raise RuntimeError("primary run")

        def cleanup(self):
            raise OSError("cleanup failure")

    monkeypatch.setattr(cross_run, "transport_for", lambda _: Transport())
    # No file copies: a missing local build still exercises prepare and cleanup.
    cases = [] if phase == "setup" else [cross_run.Case("sample", "")]
    if phase == "setup":
        result = cross_run._run_one_host(
            cross_run.Host("fake", "target", "ssh"),
            cases,
            {},
            {},
            keep_remote=False,
            verbose=False,
        )
        assert "primary setup" in result.setup_error
        assert result.cleanup_error == "cleanup failure"
    else:
        binary = tmp_path / "binary"
        binary.write_bytes(b"executable")
        with pytest.raises(BaseExceptionGroup) as error:
            cross_run._run_one_host(
                cross_run.Host("fake", "target", "ssh"),
                cases,
                {("target", "sample"): (binary, "")},
                {"sample": "ok"},
                keep_remote=False,
                verbose=False,
            )
        assert len(error.value.exceptions) == 2
        assert str(error.value.exceptions[0]).startswith("primary")
        assert str(error.value.exceptions[1]) == "cleanup failure"


@pytest.mark.skipif(os.name == "nt", reason="POSIX SSH shell command contract")
@pytest.mark.parametrize("prepare_failure", [False, True])
def test_ssh_nonce_child_cleanup_preserves_parent_and_siblings(
    monkeypatch, tmp_path, prepare_failure
):
    parent = tmp_path / "parent with 'quotes'"
    parent.mkdir()
    sentinel = parent / "sibling"
    sentinel.write_bytes(b"sentinel")
    host = cross_run.Host("local-shell", "target", "ssh", remote_dir=str(parent))
    transport = cross_run.SSHTransport(host)
    commands = []

    def local_shell(command, **kwargs):
        commands.append(command)
        # Execute the actual generated POSIX shell at the raw behavior boundary;
        # no SSH daemon, provider or external host is contacted.
        proc = run_custody_subject_process(
            ["/bin/sh", "-c", command[-1]], timeout=10, capture_output=True, text=True
        )
        if prepare_failure and len(commands) == 1:
            raise subprocess.TimeoutExpired(command, 60)
        return proc

    monkeypatch.setattr(cross_run, "_guarded_run", local_shell)
    if prepare_failure:
        with pytest.raises(subprocess.TimeoutExpired):
            transport.prepare()
    else:
        transport.prepare()
    child = Path(transport.execution_dir)
    assert child.parent == parent and child != parent
    assert (child / ".molt-owner").read_text(encoding="utf-8") == transport._nonce
    (child / "payload").write_bytes(b"owned")
    transport.cleanup()
    assert not child.exists()
    assert list(parent.iterdir()) == [sentinel]
    assert sentinel.read_bytes() == b"sentinel"


@pytest.mark.parametrize("shell", ["sh", "powershell"])
def test_ssh_cleanup_refuses_foreign_owner_and_reports_remote_failure(
    monkeypatch, shell
):
    host = cross_run.Host(
        "host", "target", "ssh", remote_dir="/staging'parent", shell=shell
    )
    transport = cross_run.SSHTransport(host)
    commands = []

    def fail(command, **kwargs):
        commands.append(command)
        return subprocess.CompletedProcess(command, 9, "", "ownership differs")

    monkeypatch.setattr(cross_run, "_guarded_run", fail)
    with pytest.raises(RuntimeError, match="cleanup failed.*exit=9.*ownership differs"):
        transport.cleanup()
    text = commands[0][-1]
    assert ".molt-owner" in text and transport._nonce in text
    assert "molt-cross-" in text
    assert "retained" in text
    if shell == "powershell":
        assert text.count("[IO.FileAttributes]::ReparsePoint") == 2
        quoted = "'" + transport.execution_dir.replace("'", "''") + "'"
        assert f"Get-Item -Force -LiteralPath {quoted}" in text
        quoted_marker = (
            "'" + transport.remote_path(".molt-owner").replace("'", "''") + "'"
        )
        assert f"Get-Item -Force -LiteralPath {quoted_marker}" in text
        assert (
            text.index("ReparsePoint")
            < text.index("ReadAllText")
            < text.index("Remove-Item")
        )
    else:
        assert f"[ ! -L {cross_run.shlex.quote(transport.execution_dir)} ]" in text
        assert (
            f"[ ! -L {cross_run.shlex.quote(transport.remote_path('.molt-owner'))} ]"
            in text
        )


@pytest.mark.skipif(os.name == "nt", reason="POSIX SSH shell command contract")
@pytest.mark.parametrize("foreign", ["marker", "symlink"])
def test_ssh_changed_ownership_retains_child_and_never_follows_links(
    monkeypatch, tmp_path, foreign
):
    parent = tmp_path / "staging"
    parent.mkdir()
    sibling = parent / "sibling"
    sibling.mkdir()
    sentinel = sibling / "sentinel"
    sentinel.write_bytes(b"foreign")
    transport = cross_run.SSHTransport(
        cross_run.Host("local", "target", "ssh", remote_dir=str(parent))
    )

    def local_shell(command, **kwargs):
        return run_custody_subject_process(
            ["/bin/sh", "-c", command[-1]], timeout=10, capture_output=True, text=True
        )

    monkeypatch.setattr(cross_run, "_guarded_run", local_shell)
    transport.prepare()
    child = Path(transport.execution_dir)
    marker = child / ".molt-owner"
    if foreign == "marker":
        marker.write_text("foreign", encoding="utf-8")
    else:
        marker.unlink()
        child.rmdir()
        child.symlink_to(sibling, target_is_directory=True)
    with pytest.raises(RuntimeError, match="ownership differs; retained"):
        transport.cleanup()
    assert child.exists()
    assert sentinel.read_bytes() == b"foreign"


def test_cleanup_diagnostic_reaches_matrix_report_and_exit_status(
    monkeypatch, tmp_path, capsys
):
    host = cross_run.Host("test", "target", "ssh")
    result = cross_run.HostResult(
        host=host,
        cases=[cross_run.CaseResult("sample", "PASS", 0)],
        cleanup_error="owned stage retained: denied",
    )
    monkeypatch.setattr(cross_run, "SMOKE_CASES", [cross_run.Case("sample", "")])
    monkeypatch.setattr(cross_run, "_local_expected", lambda case: "")
    monkeypatch.setattr(cross_run, "parse_inventory", lambda path: [host])
    monkeypatch.setattr(cross_run, "_local_compile", lambda *a, **k: (None, "unused"))
    monkeypatch.setattr(cross_run, "_run_one_host", lambda *a, **k: result)
    # The main build workspace is an existing separate owner, not this fixture's
    # subject; contain its allocation without mutating the process-wide module.
    work = tmp_path / "build-work"
    work.mkdir()
    install_module_view(
        monkeypatch,
        "tempfile",
        cross_run.tempfile,
        cross_run,
        mkdtemp=lambda **kw: str(work),
    )
    assert cross_run.main(["--report", "--report-dir", str(tmp_path / "reports")]) == 1
    assert "[cleanup error] owned stage retained: denied" in capsys.readouterr().out
    reports = list((tmp_path / "reports").glob("*.md"))
    assert len(reports) == 1
    text = reports[0].read_text(encoding="utf-8")
    assert "test — cleanup error" in text and "owned stage retained: denied" in text


def test_sealed_unacknowledged_create_keeps_unknown_custody(monkeypatch, tmp_path):
    transport = cross_run.SealedRootTransport()
    transport._root_unit = "molt-release-import-" + "b" * 32 + ".service"
    transport._unresolved.add("molt-release-" + "a" * 32 + ".service")
    calls = []
    monkeypatch.setattr(transport, "_stop", lambda unit: calls.append(unit))
    sentinel = tmp_path / "retained-root"
    sentinel.write_bytes(b"sealed source")
    with pytest.raises(RuntimeError, match="creation outcome unknown"):
        transport.remove_sealed_root()
    assert calls == [] and sentinel.read_bytes() == b"sealed source"


@pytest.mark.parametrize("operation", ["claim", "stop"])
@pytest.mark.parametrize("index", [0, 1])
def test_sealed_provider_rejects_boolean_invocation_before_control(
    monkeypatch, operation, index
):
    from tests.tools.test_release_sealed_replay import (
        _systemd_observation,
        _typed_observation,
    )

    _, _, _, interfaces = _systemd_observation()
    unit = interfaces["Unit"]["Id"]
    invocation = [0, 1] * 8
    interfaces["Unit"]["InvocationID"] = invocation.copy()
    interfaces["Unit"]["InvocationID"][index] = bool(invocation[index])
    raw = _typed_observation(interfaces)
    transport = cross_run.SealedRootTransport()
    transport._owned[unit] = invocation
    monkeypatch.setattr(
        transport, "_show", lambda _: (raw, cross_run.parse_systemd_observation(raw))
    )
    calls = []
    monkeypatch.setattr(transport, "_control", lambda *a, **kw: calls.append(a))
    with pytest.raises(ValueError):
        if operation == "claim":
            transport._claim(unit, interfaces["Unit"]["Description"])
        else:
            transport._stop(unit)
    assert calls == [] and transport._owned[unit] == invocation


def _compilation_execution_record():
    # Independent wire oracle: deliberately distinct from replay's budgets.
    return {
        "schema": "molt.sealed-execution.v1",
        "mode": "compilation",
        "memory_max_bytes": 2147483648,
        "workspace_max_bytes": 536870912,
        "runtime_max_seconds": 300,
    }


def _compilation_systemd_observation():
    from tests.tools.test_release_sealed_replay import _systemd_observation

    nonce, root, command, interfaces = _systemd_observation()
    service = interfaces["Service"]
    service.update(
        WorkingDirectory="/work",
        ReadWritePaths=["/work"],
        NoExecPaths=["/evidence", "/work"],
        MemoryMax=2147483648,
        RuntimeMaxUSec=300000000,
        LimitFSIZE=536870912,
        LimitFSIZESoft=536870912,
    )
    service["TemporaryFileSystem"] = [
        row for row in service["TemporaryFileSystem"] if row[0] != "/tmp"
    ]
    service["TemporaryFileSystem"].append(
        ["/work", "rw,noexec,nosuid,nodev,size=536870912,mode=1777"]
    )
    return nonce, root, command, interfaces


def test_sealed_execution_projection_has_one_strict_wire_contract():
    record = _compilation_execution_record()
    execution = cross_run.SealedExecutionProjection.compilation(
        memory_max_bytes=2147483648,
        workspace_max_bytes=536870912,
        runtime_max_seconds=300,
    )
    assert execution.to_dict() == record
    assert cross_run.SealedExecutionProjection.from_dict(record) == execution
    assert cross_run.SEALED_REPLAY_EXECUTION.to_dict() == {
        "schema": "molt.sealed-execution.v1",
        "mode": "replay",
        "memory_max_bytes": 1073741824,
        "workspace_max_bytes": 67108864,
        "runtime_max_seconds": 60,
    }


@pytest.mark.parametrize(
    "field", ["memory_max_bytes", "workspace_max_bytes", "runtime_max_seconds"]
)
@pytest.mark.parametrize("value", [True, False, 0, -1, 1.0, "300", None, 2**63])
def test_sealed_execution_projection_rejects_invalid_budget(field, value):
    record = _compilation_execution_record()
    record[field] = value
    with pytest.raises(ValueError, match="bounded positive integer"):
        cross_run.SealedExecutionProjection.from_dict(record)


@pytest.mark.parametrize(
    "change",
    [
        lambda row: row.update(schema="molt.sealed-execution.v0"),
        lambda row: row.update(mode="compile"),
        lambda row: row.update(mode=True),
        lambda row: row.update(exec_workspace=True),
        lambda row: row.pop("workspace_max_bytes"),
        lambda row: row.update(mode="replay"),
    ],
)
def test_sealed_execution_projection_rejects_unknown_or_incomplete_policy(change):
    record = _compilation_execution_record()
    change(record)
    with pytest.raises(ValueError):
        cross_run.SealedExecutionProjection.from_dict(record)


def test_sealed_compilation_and_replay_use_independent_effective_policy_oracles():
    from tests.tools.test_release_sealed_replay import (
        _systemd_observation,
        _typed_observation,
    )

    nonce, root, command, replay = _systemd_observation()
    cross_run.validate_sealed_systemd_configuration(
        _typed_observation(replay), nonce=nonce, root=root, command=command
    )
    nonce, root, command, compilation = _compilation_systemd_observation()
    projection = cross_run.SealedExecutionProjection.from_dict(
        _compilation_execution_record()
    )
    cross_run.validate_sealed_systemd_configuration(
        _typed_observation(compilation),
        nonce=nonce,
        root=root,
        command=command,
        projection=projection,
    )
    # Neither the legacy replay boundary nor a different trusted budget may
    # approve an otherwise well-formed compilation observation.
    for expected in (
        cross_run.SEALED_REPLAY_EXECUTION,
        cross_run.SealedExecutionProjection.compilation(
            memory_max_bytes=1073741824,
            workspace_max_bytes=536870912,
            runtime_max_seconds=300,
        ),
    ):
        with pytest.raises(ValueError, match="effective configuration differs"):
            cross_run.validate_sealed_systemd_configuration(
                _typed_observation(compilation),
                nonce=nonce,
                root=root,
                command=command,
                projection=expected,
            )


@pytest.mark.parametrize(
    "field,value",
    [
        ("ReadOnlyPaths", []),
        ("ReadWritePaths", ["/work", "/bin"]),
        ("NoExecPaths", ["/tmp", "/evidence"]),
        ("WorkingDirectory", "/app"),
        ("MemoryMax", 2147483649),
        ("RuntimeMaxUSec", 300000001),
        ("LimitFSIZE", 536870913),
        ("LimitFSIZESoft", 536870913),
        ("PrivateNetwork", False),
        ("BindPaths", [["/host", "/work", False, 0]]),
        ("Environment", ["PATH=/bin", "HOME=/work"]),
    ],
)
def test_sealed_compilation_rejects_policy_weakening(field, value):
    from tests.tools.test_release_sealed_replay import _typed_observation

    nonce, root, command, interfaces = _compilation_systemd_observation()
    interfaces["Service"][field] = value
    with pytest.raises(ValueError, match=field):
        cross_run.validate_sealed_systemd_configuration(
            _typed_observation(interfaces),
            nonce=nonce,
            root=root,
            command=command,
            projection=cross_run.SealedExecutionProjection.from_dict(
                _compilation_execution_record()
            ),
        )


@pytest.mark.parametrize(
    "options",
    [
        "rw,nosuid,nodev,size=536870912,mode=1777",
        "rw,noexec,nosuid,nodev,size=536870913,mode=1777",
        "rw,noexec,nosuid,nodev,mode=1777",
    ],
)
def test_sealed_compilation_rejects_executable_or_unbounded_workspace(options):
    from tests.tools.test_release_sealed_replay import _typed_observation

    nonce, root, command, interfaces = _compilation_systemd_observation()
    interfaces["Service"]["TemporaryFileSystem"][-1] = ["/work", options]
    with pytest.raises(ValueError, match="TemporaryFileSystem"):
        cross_run.validate_sealed_systemd_configuration(
            _typed_observation(interfaces),
            nonce=nonce,
            root=root,
            command=command,
            projection=cross_run.SealedExecutionProjection.from_dict(
                _compilation_execution_record()
            ),
        )


@pytest.mark.parametrize("compilation", [False, True])
@pytest.mark.parametrize(
    "extent", [None, "large-export", "stdout-over-budget", "stderr-over-budget"]
)
def test_sealed_transport_retains_the_executed_projection(
    monkeypatch, tmp_path, compilation, extent
):
    from tests.tools.test_release_sealed_replay import (
        _systemd_observation,
        _typed_observation,
    )

    nonce, root, command, interfaces = (
        _compilation_systemd_observation() if compilation else _systemd_observation()
    )
    projection = (
        cross_run.SealedExecutionProjection.from_dict(_compilation_execution_record())
        if compilation
        else cross_run.SEALED_REPLAY_EXECUTION
    )
    raw = _typed_observation(interfaces)
    transport = cross_run.SealedRootTransport()
    transport._root = root
    transport._files = []
    transport._execution = projection
    transport._provider_identity = {}
    transport._evidence = tmp_path
    monkeypatch.setattr(cross_run, "_sealed_owned_root", lambda root: [])
    monkeypatch.setattr(transport, "_provider", lambda: {})
    monkeypatch.setattr(cross_run.secrets, "token_hex", lambda size: nonce)
    monkeypatch.setattr(
        transport, "_show", lambda unit: (raw, cross_run.parse_systemd_observation(raw))
    )
    monkeypatch.setattr(
        transport,
        "_control",
        lambda args, **kwargs: subprocess.CompletedProcess(args, 0, "loaded\n", ""),
    )

    def stop(unit):
        transport._owned.pop(unit)
        transport._unresolved.discard(unit)
        return {"fixture": "transport teardown only"}

    monkeypatch.setattr(transport, "_stop", stop)
    launches = []

    def guarded(args, **kwargs):
        launches.append(args)
        kwargs["stdout_capture_path"].write_bytes(b"")
        kwargs["stderr_capture_path"].write_bytes(b"")
        if extent is not None:
            stream = (
                "stderr_capture_path"
                if extent == "stderr-over-budget"
                else "stdout_capture_path"
            )
            size = (
                16 * 1024 * 1024 + 1
                if extent in {"large-export", "stderr-over-budget"}
                else projection.stdout_max_bytes + 1
            )
            with kwargs[stream].open("r+b") as output:
                output.truncate(size)  # Sparse fixture; no large allocation.
        return subprocess.CompletedProcess(args, 0, "", "")

    monkeypatch.setattr(cross_run, "_guarded_run", guarded)
    if (
        extent in {"stdout-over-budget", "stderr-over-budget"}
        or extent == "large-export"
        and not compilation
    ):
        with pytest.raises(ValueError, match="bounded transport"):
            transport.run_sealed(command, timeout=9, projection=projection)
        assert not transport._owned and not transport._unresolved
        return
    result = transport.run_sealed(command, timeout=9, projection=projection)
    assert result["execution"] == projection.to_dict()
    assert "--property=ReadOnlyPaths=/" in launches[0]
    assert (
        "--property=ReadWritePaths=/work"
        if compilation
        else "--property=ReadWritePaths="
    ) in launches[0]
    intent = json.loads(
        (tmp_path / (nonce + ".intent.json")).read_text(encoding="utf-8")
    )
    assert intent["execution"] == result["execution"]


@pytest.mark.parametrize("imported_mode", [None, "replay", "compilation"])
def test_sealed_execution_rejects_projection_substitution_before_observation(
    monkeypatch, imported_mode
):
    compilation = cross_run.SealedExecutionProjection.from_dict(
        _compilation_execution_record()
    )
    transport = cross_run.SealedRootTransport()
    transport._execution = (
        cross_run.SEALED_REPLAY_EXECUTION
        if imported_mode == "replay"
        else compilation
        if imported_mode == "compilation"
        else None
    )
    requested = (
        cross_run.SEALED_REPLAY_EXECUTION
        if imported_mode == "compilation"
        else compilation
    )
    monkeypatch.setattr(
        transport, "_provider", lambda: pytest.fail("mismatch reached provider")
    )
    monkeypatch.setattr(
        cross_run,
        "_sealed_owned_root",
        lambda _: pytest.fail("mismatch reached imported root"),
    )
    with pytest.raises(ValueError, match="imported root projection"):
        transport.run_sealed([], timeout=9, projection=requested)


@pytest.mark.parametrize("compilation", [False, True])
def test_sealed_import_passes_projection_to_archive_admission(
    monkeypatch, tmp_path, compilation
):
    import hashlib
    from tools.release import execution_root

    projection = (
        cross_run.SealedExecutionProjection.from_dict(_compilation_execution_record())
        if compilation
        else cross_run.SEALED_REPLAY_EXECUTION
    )
    transport = cross_run.SealedRootTransport()
    archive = tmp_path / "rootfs.tar"
    archive.write_bytes(b"archive")
    digest = hashlib.sha256(b"archive").hexdigest()
    install_module_view(monkeypatch, "sys", cross_run.sys, cross_run, platform="linux")
    monkeypatch.setattr(transport, "_provider", lambda: {})
    monkeypatch.setattr(
        cross_run, "validate_sealed_systemd_provider", lambda *a, **k: None
    )
    descriptors = []

    def snapshot(path, *, sha256):
        assert path == archive and sha256 == digest
        descriptor = os.open(path, os.O_RDONLY)
        descriptors.append(descriptor)
        return descriptor, 7

    monkeypatch.setattr(cross_run, "_sealed_archive_snapshot", snapshot)
    monkeypatch.setattr(execution_root, "root_inventory", lambda _: [])

    class ArchiveBoundaryReached(Exception):
        pass

    def admit(path, root, *, expected_archive, projection):
        assert path == archive and root == tmp_path / "rootfs"
        assert expected_archive == {"sha256": digest, "size": 7}
        assert projection.to_dict() == (
            _compilation_execution_record()
            if compilation
            else {
                "schema": "molt.sealed-execution.v1",
                "mode": "replay",
                "memory_max_bytes": 1073741824,
                "workspace_max_bytes": 67108864,
                "runtime_max_seconds": 60,
            }
        )
        # Stop at the archive-admission boundary, before evidence creation or
        # service dispatch. Failed admission must close its private snapshot.
        raise ArchiveBoundaryReached

    monkeypatch.setattr(execution_root, "validate_sealed_tar", admit)
    monkeypatch.setattr(
        transport,
        "_control",
        lambda *a, **k: pytest.fail("unadmitted import dispatched"),
    )
    with pytest.raises(ArchiveBoundaryReached):
        transport.import_sealed_root(
            archive,
            sha256=digest,
            arch="aarch64",
            evidence=tmp_path / "evidence",
            projection=projection,
        )
    assert transport._execution is None
    assert not (tmp_path / "evidence").exists()
    assert len(descriptors) == 1
    with pytest.raises(OSError):
        os.fstat(descriptors[0])


@pytest.mark.skipif(not hasattr(os, "memfd_create"), reason="Linux sealed memfd")
def test_sealed_archive_snapshot_keeps_original_bytes_and_refuses_writes(tmp_path):
    import hashlib

    archive = tmp_path / "archive"
    archive.write_bytes(b"original snapshot bytes")
    descriptor, size = cross_run._sealed_archive_snapshot(
        archive, sha256=hashlib.sha256(b"original snapshot bytes").hexdigest()
    )
    try:
        archive.write_bytes(b"changed source")
        assert size == len(b"original snapshot bytes")
        assert os.read(descriptor, size + 1) == b"original snapshot bytes"
        with pytest.raises(OSError):
            os.write(descriptor, b"replacement")
        with pytest.raises(OSError):
            os.ftruncate(descriptor, 0)
    finally:
        os.close(descriptor)


@pytest.mark.skipif(not hasattr(os, "memfd_create"), reason="Linux sealed memfd")
@pytest.mark.parametrize("change", ["grow", "rewrite", "replace"])
def test_sealed_archive_snapshot_rejects_mutation_and_closes_fd(
    monkeypatch, tmp_path, change
):
    import hashlib
    from molt import toolchain_identity

    archive = tmp_path / "archive"
    archive.write_bytes(b"original snapshot bytes")
    real_chunks = toolchain_identity.iter_stable_regular_file_chunks
    real_memfd = os.memfd_create
    descriptors = []

    def memfd(*args):
        descriptor = real_memfd(*args)
        descriptors.append(descriptor)
        return descriptor

    def chunks(opened, **kwargs):
        for chunk in real_chunks(opened, **kwargs):
            yield chunk
            if change == "grow":
                with archive.open("ab") as target:
                    target.write(b"extra")
            elif change == "rewrite":
                archive.write_bytes(b"original snapshot bytes")
            else:
                replacement = tmp_path / "replacement"
                replacement.write_bytes(b"original snapshot bytes")
                os.replace(replacement, archive)

    install_module_view(monkeypatch, "os", os, cross_run, memfd_create=memfd)
    monkeypatch.setattr(toolchain_identity, "iter_stable_regular_file_chunks", chunks)
    with pytest.raises((ValueError, OSError)):
        cross_run._sealed_archive_snapshot(
            archive, sha256=hashlib.sha256(b"original snapshot bytes").hexdigest()
        )
    assert len(descriptors) == 1
    with pytest.raises(OSError):
        os.fstat(descriptors[0])


@pytest.mark.skipif(not hasattr(os, "memfd_create"), reason="Linux sealed memfd")
def test_sealed_archive_snapshot_checks_bound_before_allocating(monkeypatch, tmp_path):
    archive = tmp_path / "archive"
    with archive.open("wb") as output:
        output.truncate(1024**3 + 1)
    install_module_view(
        monkeypatch,
        "os",
        os,
        cross_run,
        memfd_create=lambda *a: pytest.fail("oversized source allocated a snapshot"),
    )
    with pytest.raises(ValueError, match="size limit"):
        cross_run._sealed_archive_snapshot(archive, sha256="a" * 64)


def test_sealed_import_rejects_replacement_of_active_projection(monkeypatch, tmp_path):
    transport = cross_run.SealedRootTransport()
    transport._execution = cross_run.SEALED_REPLAY_EXECUTION
    monkeypatch.setattr(
        transport, "_provider", lambda: pytest.fail("second import reached provider")
    )
    with pytest.raises(ValueError, match="existing root or unresolved custody"):
        transport.import_sealed_root(
            tmp_path / "another.tar",
            sha256="a" * 64,
            arch="aarch64",
            evidence=tmp_path / "evidence",
            projection=cross_run.SealedExecutionProjection.from_dict(
                _compilation_execution_record()
            ),
        )


@pytest.mark.parametrize("change", ["writable-tmp", "masked-tmp", "noexec-tmp"])
def test_sealed_compilation_cannot_replace_readonly_installed_tmp_inputs(change):
    from tests.tools.test_release_sealed_replay import _typed_observation

    nonce, root, command, interfaces = _compilation_systemd_observation()
    service = interfaces["Service"]
    assert service["ReadOnlyPaths"] == ["/"]
    assert all(row[0] != "/tmp" for row in service["TemporaryFileSystem"])
    if change == "writable-tmp":
        service["ReadWritePaths"].append("/tmp")
    elif change == "masked-tmp":
        service["TemporaryFileSystem"].append(
            ["/tmp", "rw,noexec,nosuid,nodev,size=64m,mode=1777"]
        )
    else:
        service["NoExecPaths"].append("/tmp")
    with pytest.raises(ValueError, match="effective configuration differs"):
        cross_run.validate_sealed_systemd_configuration(
            _typed_observation(interfaces),
            nonce=nonce,
            root=root,
            command=command,
            projection=cross_run.SealedExecutionProjection.from_dict(
                _compilation_execution_record()
            ),
        )


@pytest.fixture
def pinned_archive_seed(tmp_path, monkeypatch):
    import hashlib
    from molt import tool_releases

    data = b"controller-pinned artifact\n"
    source = tmp_path / "transferred-seed"
    source.write_bytes(data)
    monkeypatch.setattr(
        tool_releases.urllib.request,
        "build_opener",
        lambda *_: pytest.fail("explicit archive seed opened the network"),
    )
    return {
        "url": "https://github.com/example/tool/releases/download/v1/archive.zip",
        "size": len(data),
        "sha256": hashlib.sha256(data).hexdigest(),
        "downloads": tmp_path / "downloads",
        "source": source,
    }


@pytest.mark.parametrize("cached", [False, True])
def test_pinned_archive_seed_imports_exact_bytes_without_network(
    pinned_archive_seed, cached
):
    from molt import tool_releases

    args = pinned_archive_seed
    data = b"controller-pinned artifact\n"
    cache = args["downloads"]
    cache.mkdir()
    destination = cache / "archive.zip"
    if cached:
        destination.write_bytes(data)
    result = tool_releases.provision_archive(**args)
    assert result == destination
    assert result.read_bytes() == data
    assert args["source"].read_bytes() == data
    assert not any(child.is_dir() for child in cache.iterdir())


@pytest.mark.parametrize("cached", [False, True])
@pytest.mark.parametrize("defect", ["short", "long", "digest", "absent"])
def test_pinned_archive_seed_refuses_invalid_source_even_with_valid_cache(
    pinned_archive_seed, cached, defect
):
    from molt import tool_releases

    args = pinned_archive_seed
    source = args["source"]
    data = b"controller-pinned artifact\n"
    cache = args["downloads"]
    cache.mkdir()
    destination = cache / "archive.zip"
    previous = data if cached else b"retain the previous cache generation"
    destination.write_bytes(previous)
    if defect == "absent":
        source.unlink()
    else:
        source.write_bytes(
            {
                "short": data[:-1],
                "long": data + b"x",
                "digest": b"x" * len(data),
            }[defect]
        )
    with pytest.raises(tool_releases.ToolReleaseError, match="pinned archive"):
        tool_releases.provision_archive(**args)
    assert destination.read_bytes() == previous
    assert not any(child.is_dir() for child in cache.iterdir())


@pytest.mark.parametrize("existing", [False, True])
def test_pinned_archive_seed_publication_failure_preserves_cache(
    pinned_archive_seed, monkeypatch, existing
):
    from molt import tool_releases

    args = pinned_archive_seed
    cache = args["downloads"]
    cache.mkdir()
    destination = cache / "archive.zip"
    if existing:
        destination.write_bytes(b"previous generation")

    def failed_publication(*_):
        raise OSError("independent publication interruption")

    monkeypatch.setattr(
        tool_releases,
        "durable_replace" if existing else "durable_publish_exclusive",
        failed_publication,
    )
    with pytest.raises(
        tool_releases.ToolReleaseError, match="independent publication interruption"
    ):
        tool_releases.provision_archive(**args)
    if existing:
        assert destination.read_bytes() == b"previous generation"
    else:
        assert not destination.exists()
    assert args["source"].read_bytes() == b"controller-pinned artifact\n"
    assert not any(child.is_dir() for child in cache.iterdir())


@pytest.mark.parametrize("mutation", ["replace", "rewrite"])
def test_pinned_archive_seed_closes_source_fence_before_publication(
    pinned_archive_seed, monkeypatch, mutation, tmp_path
):
    from molt import tool_releases

    args = pinned_archive_seed
    source = args["source"]
    cache = args["downloads"]
    cache.mkdir()
    destination = cache / "archive.zip"
    destination.write_bytes(b"previous generation")
    actual_identity = tool_releases.stable_regular_file_handle_identity
    mutated = False

    def mutate_after_pin(opened, **kwargs):
        nonlocal mutated
        identity = actual_identity(opened, **kwargs)
        if opened.path == source:
            mutated = True
            # Identical bytes make the closing identity fence the oracle;
            # hashing the copied bytes alone would admit this substitution.
            if mutation == "replace":
                replacement = tmp_path / "replacement"
                replacement.write_bytes(b"controller-pinned artifact\n")
                os.replace(replacement, source)
            else:
                source.write_bytes(b"controller-pinned artifact\n")
        return identity

    monkeypatch.setattr(
        tool_releases, "stable_regular_file_handle_identity", mutate_after_pin
    )
    with pytest.raises(tool_releases.ToolReleaseError, match="changed"):
        tool_releases.provision_archive(**args)
    assert mutated
    assert destination.read_bytes() == b"previous generation"
    assert not any(child.is_dir() for child in cache.iterdir())


def _run_stdio_child(code: str, cwd: Path) -> subprocess.CompletedProcess[str]:
    # The raw interpreter's standard streams are the test subject.
    return run_custody_subject_process(
        [sys.executable, "-B", "-c", code],
        timeout=60,
        cwd=cwd,
        capture_output=True,
        text=True,
        check=False,
    )


def test_worker_standard_streams_reach_the_log_and_inherit_to_children(tmp_path):
    """The bat00 worker lost sys.stderr: its children inherited invalid handles."""
    log = tmp_path / "worker.log"
    repo = Path(__file__).resolve().parents[2]
    code = (
        "import subprocess, sys\n"
        f"sys.path.insert(0, {str(repo)!r})\n"
        "from pathlib import Path\n"
        "from tools.trunk_loop import bind_standard_streams\n"
        f"bind_standard_streams(Path({str(log)!r}))\n"
        "print('worker-out')\n"
        "print('worker-err', file=sys.stderr)\n"
        "print('stdin=' + repr(sys.stdin.read()))\n"
        "subprocess.run([sys.executable, '-c', \"import sys; print('child-out'); "
        "print('child-err', file=sys.stderr)\"], check=True)\n"
    )
    result = _run_stdio_child(code, tmp_path)
    assert result.returncode == 0, result.stderr
    # Nothing escapes to the launcher's pipes; everything lands in the log.
    assert result.stdout == "" and result.stderr == ""
    text = log.read_text(encoding="utf-8")
    for line in ("worker-out", "worker-err", "stdin=''", "child-out", "child-err"):
        assert line in text


def test_windows_standard_handles_point_at_the_rebound_descriptors(tmp_path):
    """On Windows the OS std handles must follow fds 0, 1 and 2 (WinError 6)."""
    log = tmp_path / "worker.log"
    repo = Path(__file__).resolve().parents[2]
    code = (
        "import sys\n"
        f"sys.path.insert(0, {str(repo)!r})\n"
        "from pathlib import Path\n"
        "from tools.trunk_loop import bind_standard_streams\n"
        "calls = []\n"
        "bind_standard_streams(Path(%r), set_std_handle=lambda w, h: calls.append((w, h)),"
        " get_osfhandle=lambda fd: 1000 + fd)\n"
        "sys.__stdout__.flush()\n"
        "open(%r, 'w').write(repr(calls))\n"
    ) % (str(log), str(tmp_path / "calls.txt"))
    result = _run_stdio_child(code, tmp_path)
    assert result.returncode == 0, result.stderr
    assert (tmp_path / "calls.txt").read_text(
        encoding="utf-8"
    ) == "[(-10, 1000), (-11, 1001), (-12, 1002)]"


def test_run_lifecycle_table_is_exhaustive_and_terminal_states_have_no_exits():
    """docs/design/state_machines.md, trunk_loop run: every state has a row;
    terminal states refuse every edge, so no record leaves COLLECTED."""
    RunState = trunk_loop.RunState
    assert set(trunk_loop.RUN_TRANSITIONS) == set(RunState)
    terminals = {s for s, exits in trunk_loop.RUN_TRANSITIONS.items() if not exits}
    assert terminals == set(trunk_loop._TERMINAL_RUN_STATES)
    for terminal in terminals:
        assert trunk_loop.RUN_TRANSITIONS[terminal] == frozenset()
        for target in RunState:
            record = {"run_id": "r", "state": terminal.value}
            with pytest.raises(trunk_loop.InvalidRunTransition):
                trunk_loop.transition(record, target)
            assert record["state"] == terminal.value
    record = {"run_id": "r", "state": "preparing"}
    trunk_loop.transition(record, RunState.LAUNCHED, launcher_pid=7)
    assert (record["state"], record["launcher_pid"]) == ("launched", 7)
    with pytest.raises(trunk_loop.InvalidRunTransition):
        trunk_loop.transition(record, RunState.ABANDONED)
    with pytest.raises(ValueError):
        trunk_loop.transition({"state": "finished"}, RunState.COLLECTED)


@pytest.mark.parametrize("terminal_status", ["success", "failure"])
def test_collect_answers_a_collected_run_from_its_record_without_the_remote(
    tmp_path, monkeypatch, terminal_status
):
    """A collected run whose remote stage was retired used to be re-observed:
    no worker, no terminal, so worker_vanished overwrote COLLECTED with
    VANISHED. COLLECTED is terminal; collect answers from the record."""
    import hashlib

    record_path = tmp_path / "run.json"
    archive = tmp_path / "results.zip"
    archive.write_bytes(b"retained evidence")
    record = {
        "schema": trunk_loop.SCHEMA,
        "run_id": "collected-run",
        "state": "collected",
        "terminal": {
            "status": terminal_status,
            "archive_sha256": hashlib.sha256(b"retained evidence").hexdigest(),
        },
        # Already retired: a retired terminal run never contacts its host.
        "remote_retirement": {"status": "retired", "observed_at": "t", "detail": ""},
    }
    record_path.write_text(json.dumps(record), encoding="utf-8")
    monkeypatch.setattr(
        trunk_loop,
        "transfer_for_record",
        lambda _record: pytest.fail("a collected run contacted its remote"),
    )
    expected = 0 if terminal_status == "success" else 1
    assert trunk_loop.collect(record_path, wait=False) == expected
    assert json.loads(record_path.read_text(encoding="utf-8")) == record
    archive.write_bytes(b"changed evidence")
    with pytest.raises(ValueError, match="lost or changed its retained archive"):
        trunk_loop.collect(record_path, wait=False)


def test_collect_reports_a_vanished_or_abandoned_run_without_the_remote(
    tmp_path, monkeypatch
):
    monkeypatch.setattr(
        trunk_loop,
        "transfer_for_record",
        lambda _record: pytest.fail("a terminal run contacted its remote"),
    )
    record_path = tmp_path / "run.json"
    for record, error, match in (
        (
            {
                "run_id": "v",
                "state": "vanished",
                "vanished": {
                    "observed_at": "t",
                    "reason": "the process no longer exists",
                },
            },
            trunk_loop.WorkerVanished,
            "recorded vanished at t: the process no longer exists",
        ),
        (
            {"run_id": "a", "state": "abandoned", "abandoned": {"error": "OSError: x"}},
            RuntimeError,
            "abandoned before any launch",
        ),
    ):
        record_path.write_text(json.dumps(record), encoding="utf-8")
        with pytest.raises(error, match=match):
            trunk_loop.collect(record_path, wait=False)
        assert json.loads(record_path.read_text(encoding="utf-8")) == record


@pytest.mark.parametrize("failure", ["preparation", "launch"])
def test_start_closes_a_failed_preparation_and_keeps_a_failed_launch_collectable(
    tmp_path, monkeypatch, failure
):
    """A start that failed before any launch left PREPARING forever, with no
    reason. It is ABANDONED now. A failure at the launch command may have
    started a worker, so the run stays PREPARING (collect can still find its
    terminal receipt) and records the launch error."""
    from argparse import Namespace

    from molt import disk_capacity, dx

    host = cross_run.Host(name="host", target="aarch64-apple-darwin", transport="ssh")

    class Transport:
        _nonce = "0" * 32
        execution_dir = "/owned/molt-cross-" + "0" * 32

        def __init__(self, _host):
            pass

        def shell_command(self, _script):
            raise OSError("launch connection dropped")

    class Authorities:
        SSHTransport = Transport
        DetachedLauncher = cross_run.DetachedLauncher
        HostOS = cross_run.HostOS

    monkeypatch.setattr(trunk_loop, "authorities", lambda: Authorities)
    monkeypatch.setattr(trunk_loop, "selected_host", lambda *_a, **_k: host)
    monkeypatch.setattr(trunk_loop, "exact_commit", lambda name, _repo: "1" * 40)
    monkeypatch.setattr(trunk_loop, "checked", lambda *_a, **_k: "")
    monkeypatch.setattr(
        trunk_loop, "host_paths", lambda _host, nonce: ("/w/trunk-" + nonce, "/w/c")
    )
    monkeypatch.setattr(dx, "artifact_root", lambda _repo: tmp_path)

    def admit(roots: tuple[Path, ...], *, artifact_root: Path) -> None:
        assert artifact_root == tmp_path
        (run_root,) = roots
        assert not run_root.exists()

    monkeypatch.setattr(disk_capacity, "require_build_capacity", admit)

    def prepare(*_args, **_kwargs):
        if failure == "preparation":
            raise OSError("bundle transfer failed")
        return "launch-script"

    monkeypatch.setattr(trunk_loop, "_prepare_launch", prepare)
    args = Namespace(inventory=None, host="host", cell=["cell"], commit="1" * 40)
    with pytest.raises(OSError):
        trunk_loop.start(args, repo=tmp_path)
    (record_path,) = tmp_path.glob("evidence/trunk-loop/*/host/runs/*/run.json")
    record = json.loads(record_path.read_text(encoding="utf-8"))
    if failure == "preparation":
        assert record["state"] == trunk_loop.RunState.ABANDONED
        assert record["abandoned"]["error"] == "OSError: bundle transfer failed"
    else:
        assert record["state"] == trunk_loop.RunState.PREPARING
        assert record["launch_error"] == "OSError: launch connection dropped"


def _retirement_record(tmp_path, *, state="collected", worker=None):
    tmp_path.mkdir(parents=True, exist_ok=True)
    record_path = tmp_path / "run.json"
    record = {
        "schema": trunk_loop.SCHEMA,
        "run_id": "run-1",
        "state": state,
        "nonce": "a" * 32,
        "commit": "1" * 40,
        "controller_commit": "2" * 40,
        "stage": "/home/u/Molt/scratch/trunk-loop/molt-cross-" + "a" * 32,
        "checkout": "/home/u/Molt/worktrees/trunk-" + "a" * 32,
        "controller": "/home/u/Molt/worktrees/trunk-controller-" + "a" * 32,
    }
    if worker is not None:
        record["worker"] = worker
    record_path.write_text(json.dumps(record), encoding="utf-8")
    return record_path, record


class _RetirementTransport:
    def __init__(self, verdict: str = "retired"):
        self.scripts, self.cleaned, self.verdict = [], 0, verdict

    def shell_command(self, script: str, *, timeout: int = 60) -> str:
        self.scripts.append(script)
        return self.verdict

    def pull(self, name, target):
        target.write_text("worker log\n", encoding="utf-8")

    def remote_path(self, name):
        return "/stage/" + name

    def cleanup(self):
        self.cleaned += 1

    def cleanup_script(self) -> str:
        return "echo cleanup-stage"


def _retirement_host(monkeypatch, transport, *, inventory_matches=True):
    host = cross_run.Host(
        name="farm",
        target="x86_64-unknown-linux-gnu",
        transport="ssh",
        os=cross_run.HostOS.LINUX,
        custody_root="/home/u/Molt",
        checkout="/home/u/Molt/molt-src",
        remote_dir="/home/u/Molt/scratch/trunk-loop",
    )
    inventory = (
        host
        if inventory_matches
        else dataclasses.replace(host, remote_dir="/elsewhere")
    )
    monkeypatch.setattr(trunk_loop, "transfer_for_record", lambda _r: (host, transport))
    monkeypatch.setattr(
        trunk_loop.authorities(), "parse_inventory", lambda _path: [inventory]
    )
    monkeypatch.setattr(trunk_loop, "observe", lambda _h, _t, _w: (None, None))
    return host


def test_retirement_removes_only_the_runs_registered_worktrees_then_its_stage(
    tmp_path, monkeypatch
):
    record_path, record = _retirement_record(tmp_path)
    transport = _RetirementTransport()
    _retirement_host(monkeypatch, transport)
    status = trunk_loop.retire_remote_run(record_path, record)
    assert status is trunk_loop.RemoteRetirement.RETIRED
    (script,) = transport.scripts
    for path, commit in (
        (record["checkout"], record["commit"]),
        (record["controller"], record["controller_commit"]),
    ):
        assert f"path={path}; head={commit}" in script
    assert "worktree remove --force" in script and "prune" not in script
    assert script.index("flock -n -E 75 9") < script.index("worktree remove --force")
    assert script.index("worktree remove --force") < script.index("echo cleanup-stage")
    stored = json.loads(record_path.read_text(encoding="utf-8"))
    assert stored["state"] == "collected"
    assert stored["remote_retirement"]["status"] == trunk_loop.RemoteRetirement.RETIRED
    assert (tmp_path / "worker.log").exists()
    # Retired is final: a second call contacts nothing.
    monkeypatch.setattr(
        trunk_loop, "transfer_for_record", lambda _r: pytest.fail("retired twice")
    )
    assert (
        trunk_loop.retire_remote_run(record_path, stored)
        is trunk_loop.RemoteRetirement.RETIRED
    )


def test_retirement_defers_while_the_slot_is_held_and_refuses_live_runs(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    worker = {
        "pid": 7,
        "state": "S",
        "started": "100",
        "instance": "boot/1",
        "instance_started_at": "t",
    }
    record_path, record = _retirement_record(tmp_path, worker=worker)
    transport = _RetirementTransport(verdict="busy")
    _retirement_host(monkeypatch, transport)
    monkeypatch.setattr(
        trunk_loop, "observe", lambda *_: pytest.fail("retirement examined a PID")
    )
    assert (
        trunk_loop.retire_remote_run(record_path, record)
        is trunk_loop.RemoteRetirement.DEFERRED
    )
    assert len(transport.scripts) == 1 and transport.cleaned == 0
    live_path, live = _retirement_record(tmp_path / "live", state="launched")
    with pytest.raises(trunk_loop.InvalidRunTransition):
        trunk_loop.retire_remote_run(live_path, live)


def test_retirement_refuses_a_record_whose_host_differs_from_the_inventory(
    tmp_path, monkeypatch
):
    record_path, record = _retirement_record(tmp_path)
    transport = _RetirementTransport()
    _retirement_host(monkeypatch, transport, inventory_matches=False)
    status = trunk_loop.retire_remote_run(record_path, record)
    assert status is trunk_loop.RemoteRetirement.FAILED
    assert transport.scripts == [] and transport.cleaned == 0
    stored = json.loads(record_path.read_text(encoding="utf-8"))
    assert "differ from the inventory" in stored["remote_retirement"]["detail"]


def test_sweep_retires_only_terminal_unretired_runs_of_its_host(tmp_path, monkeypatch):
    from molt import dx

    monkeypatch.setattr(dx, "artifact_root", lambda _repo: tmp_path)
    runs = tmp_path / "evidence/trunk-loop" / ("1" * 40) / "farm" / "runs"
    done = []
    for name, state, retired in (
        ("vanished-run", "vanished", None),
        ("retired-run", "collected", "retired"),
        ("live-run", "launched", None),
    ):
        directory = runs / name
        directory.mkdir(parents=True)
        record = {
            "schema": trunk_loop.SCHEMA,
            "run_id": name,
            "state": state,
            # A run record is born with its creation time; the live run is
            # young, so the orphan sweep leaves it to its collector.
            "created_at": datetime.now(UTC).isoformat(),
        }
        if retired:
            record["remote_retirement"] = {"status": retired}
        (directory / "run.json").write_text(json.dumps(record), encoding="utf-8")
    monkeypatch.setattr(
        trunk_loop,
        "retire_remote_run",
        lambda path, record, **_kwargs: (
            done.append(record["run_id"]) or trunk_loop.RemoteRetirement.RETIRED
        ),
    )
    outcomes = trunk_loop.retire_terminal_runs("farm", repo=tmp_path)
    assert done == ["vanished-run"] and list(outcomes) == ["vanished-run"]


def test_wsl_runs_retry_only_when_the_wsl_service_does_not_answer(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """wsl.exe reaches the Windows WSL service before it starts the command;
    a service connect timeout means the command never ran, so it is retried
    (2026-11-29: farm runs failed on it under concurrent sessions). A
    command's own failure is returned at once, never rerun."""
    host = cross_run.Host(
        name="farm",
        target="x86_64-unknown-linux-gnu",
        transport="ssh",
        hostname="example.test",
        user="molt",
        wsl_distribution="guest",
    )
    transport = cross_run.SSHTransport(host)
    # wsl.exe writes its own messages as UTF-16.
    timeout = "A connection attempt failed.\r\nError code: Wsl/Service/WSAETIMEDOUT\r\n"
    timed_out = "".join(f"{char}\x00" for char in timeout)
    replies = [(1, "", timed_out), (0, "ok\n", "")]
    calls: list[list[str]] = []

    def fake(cmd: list[str], **kwargs: object) -> subprocess.CompletedProcess[str]:
        calls.append(cmd)
        code, stdout, stderr = replies.pop(0)
        return subprocess.CompletedProcess(cmd, code, stdout=stdout, stderr=stderr)

    monkeypatch.setattr(
        cross_run.harness_memory_guard, "guarded_completed_process", fake
    )
    monkeypatch.setattr(cross_run, "WSL_SERVICE_RETRY_DELAYS_S", (0.0, 0.0))
    assert transport.shell_command("true") == "ok"
    assert len(calls) == 2 and calls[0] == calls[1]
    assert "wsl.exe" in calls[0]

    replies[:] = [(2, "", "bash: false: command failed\n")]
    calls.clear()
    code, _, stderr = transport.run(["false"], timeout=5)
    assert (code, len(calls)) == (2, 1)
    assert "command failed" in stderr

    # Over SSH, wsl.exe's own message arrives on stdout: retried the same way.
    replies[:] = [(1, timed_out, ""), (0, "ok\n", "")]
    calls.clear()
    assert transport.shell_command("true") == "ok"
    assert len(calls) == 2

    # A command that prints the code in UTF-8 failed on its own: never rerun.
    replies[:] = [(1, timeout, "")]
    calls.clear()
    with pytest.raises(RuntimeError, match="Wsl/Service/WSAETIMEDOUT"):
        transport.shell_command("cat wsl.log; false")
    assert len(calls) == 1

    # A service that never answers fails after the bounded retries, readably.
    replies[:] = [(1, timed_out, "")] * 3
    calls.clear()
    with pytest.raises(RuntimeError, match="Wsl/Service/WSAETIMEDOUT"):
        transport.shell_command("true")
    assert len(calls) == 3

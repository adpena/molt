from __future__ import annotations

from dataclasses import replace
import io
import json
import os
from pathlib import Path, PureWindowsPath, PurePosixPath
import shlex
import subprocess
import sys
import tarfile
from types import SimpleNamespace

import pytest

from tools import cross_run, trunk_loop


def host_named(name):
    return next(
        h
        for h in cross_run.parse_inventory(cross_run.DEFAULT_INVENTORY)
        if h.name == name
    )


def test_farm_start_does_not_create_evidence_when_capacity_refuses(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from molt import disk_capacity, dx

    artifact = tmp_path / "artifacts"
    artifact.mkdir()
    subject = "a" * 40
    host = host_named("molt-linux")
    monkeypatch.setattr(trunk_loop, "selected_host", lambda *_a, **_kw: host)
    monkeypatch.setattr(trunk_loop, "retire_terminal_runs", lambda *_a, **_kw: None)
    monkeypatch.setattr(trunk_loop, "exact_commit", lambda *_a: subject)
    monkeypatch.setattr(trunk_loop, "checked", lambda *_a: "")
    monkeypatch.setattr(trunk_loop, "lima_backing_deficit", lambda _host, _transport: 0)
    monkeypatch.setattr(dx, "artifact_root", lambda *_a: artifact)

    def refuse(paths: tuple[Path, ...], *, artifact_root: Path) -> None:
        (target,) = paths
        assert artifact_root == artifact
        assert target.is_relative_to(artifact / "evidence" / "trunk-loop" / subject)
        assert not (artifact / "evidence").exists()
        raise RuntimeError("insufficient space for evidence")

    monkeypatch.setattr(disk_capacity, "require_build_capacity", refuse)
    args = SimpleNamespace(
        inventory=cross_run.DEFAULT_INVENTORY,
        host=host.name,
        cell=[],
        commit=subject,
    )
    with pytest.raises(RuntimeError, match="insufficient space for evidence"):
        trunk_loop.start(args, repo=tmp_path)


@pytest.mark.parametrize("name", ["macmini", "bat00", "molt-gate"])
def test_provision_transport_runs_documented_workflow_twice(name, monkeypatch):
    host = host_named(name)
    scripts = []

    class Transport:
        def wsl_root_command(self, script, *, timeout=60):
            if "dpkg-query" in script:
                return '{"installed":""}'
            assert "systemd=true" in script
            return '{"changed":false,"restart":false}'

        def windows_command(self, script):
            return json.dumps(
                {
                    "config": "[wsl2]\nmemory=24GB\nswap=4GB\nvmIdleTimeout=-1\n",
                    "disk_bytes": host.wsl_disk_gb * 1024**3,
                    "vhdx": host.wsl_vhdx,
                    "pending": False,
                }
            )

        def shell_command(self, script, *, timeout=60):
            scripts.append(script)
            if "lsblk -bdno SIZE" in script:
                return str(host.wsl_disk_gb * 1024**3)
            if script.startswith("df -Pk / |"):
                return str(2 * 1024**2)
            if "flock -n" in script:
                return ""
            if "udevadm settle" in script:
                return '{"systemd":true,"root_uuid":"root-uuid"}'
            if script.startswith("$d=Get-PSDrive"):
                return json.dumps({"free": 30 * 1024**3})
            if script.startswith(("df -Pk", "p=")):
                return str(30 * 1024**2)
            if "cache_retention" in script:
                return '{"cache":"/host/cache","epoch":null,"returncode":null}'
            assert timeout == 1800
            return '{"ok":true}'

    commit = "cccccccccccccccccccccccccccccccccccccccc"
    monkeypatch.setattr(
        trunk_loop,
        "checked",
        lambda argv: (
            commit if "rev-parse" in argv else "https://github.com/adpena/molt.git"
        ),
    )
    args = SimpleNamespace(
        inventory=cross_run.DEFAULT_INVENTORY, host=name, commit="origin/main"
    )
    first = trunk_loop.provision_host(args, transport=Transport())
    second = trunk_loop.provision_host(args, transport=Transport())
    assert first == second
    host = next(
        h
        for h in cross_run.parse_inventory(cross_run.DEFAULT_INVENTORY)
        if h.name == name
    )
    uv = trunk_loop.host_uv(host)
    assert first["commit"] == commit and first["uv"] == uv
    installs = [script for script in scripts if "sync --locked --group dev" in script]
    assert len(installs) == 2
    install = installs[0]
    # Doctor and the lock run at the provisioned commit, with the pinned uv.
    assert install.index(f"checkout --quiet --detach {commit}") < install.index(
        "sync --locked --group dev"
    )
    assert "run --locked molt doctor --json --strict" in install
    assert uv in install
    # Doctor and everything uv sync spawns resolve the pinned uv first.
    uv_dir = (PureWindowsPath if host.is_windows else PurePosixPath)(uv).parent
    head = (
        f"$env:PATH={trunk_loop.ps(str(uv_dir) + ';')}"
        if host.is_windows
        else trunk_loop.posix_path_head(host)
    )
    assert head in install
    # Every farm shell resolves the pinned uv, never the user's ~/.local/bin.
    assert not any(".local" in script for script in scripts)
    (retention,) = {script for script in scripts if "cache_retention" in script}
    path_type = PureWindowsPath if host.is_windows else PurePosixPath
    assert str(path_type(uv).parent) in retention and uv in retention
    assert "--default-toolchain none" in install
    assert "rustup show active-toolchain" in install
    # The exact commit from the public URL: never the checkout's own origin,
    # whose SSH key may prompt; a prompt fails instead of hanging.
    assert "git clone --" in install
    assert "fetch --no-tags -- " in install and commit in install
    assert "fetch origin" not in install and "GIT_TERMINAL_PROMPT" in install
    assert installs[0] == installs[1]
    assert "envs/molt-dx-py312" not in install
    if name == "molt-gate":
        assert any(script.startswith("df -Pk /mnt/c ") for script in scripts)


@pytest.mark.parametrize(
    "changed,restart", [(True, True), (False, True), (False, False)]
)
def test_guest_boot_configuration_restart_and_root_uuid_admission(changed, restart):
    events = []

    class Transport:
        def shell_command(self, script):
            events.append("lock" if "flock -n" in script else "admit")
            return (
                ""
                if "flock -n" in script
                else '{"systemd":true,"root_uuid":"root-uuid"}'
            )

        def wsl_root_command(self, script, *, timeout=60):
            if "dpkg-query" in script:
                events.append("packages")
                return '{"installed":""}'
            events.append("configure")
            return json.dumps({"changed": changed, "restart": restart})

    host = host_named("molt-gate")
    if restart:
        with pytest.raises(ValueError, match="farm operator restart"):
            trunk_loop.provision_wsl_guest(host, Transport())
        assert events == ["lock", "packages", "configure"]
        return
    assert trunk_loop.provision_wsl_guest(host, Transport()) == {
        "systemd": True,
        "root_uuid": "root-uuid",
        "packages_installed": [],
        "config_changed": changed,
    }
    assert events == ["lock", "packages", "configure", "admit"]


@pytest.mark.parametrize("approved", [True, False])
def test_guest_packages_install_only_with_the_owner_approval(approved):
    """The owner approved apt installs for molt-gate alone (2026-11-04)."""
    roots = []

    class Transport:
        def shell_command(self, script):
            return "" if "flock -n" in script else '{"systemd":true,"root_uuid":"u"}'

        def wsl_root_command(self, script, *, timeout=60):
            roots.append((script, timeout))
            if "dpkg-query" in script:
                return '{"installed":"cmake udev"}'
            return '{"changed":false,"restart":false}'

        def windows_command(self, script):
            raise AssertionError("no restart was requested")

    host = replace(host_named("molt-gate"), install_system_packages=approved)
    result = trunk_loop.provision_wsl_guest(host, Transport())
    package_scripts = [(s, t) for s, t in roots if "dpkg-query" in s]
    if approved:
        [(script, timeout)] = package_scripts
        assert timeout == 1800
        for package in (*trunk_loop.LINUX_SYSTEM_PACKAGES, "systemd", "udev"):
            assert f" {package}" in script
        assert "DEBIAN_FRONTEND=noninteractive" in script
        assert "apt-get install -y --no-install-recommends $missing" in script
        assert result["packages_installed"] == ["cmake", "udev"]
    else:
        assert package_scripts == []
        assert result["packages_installed"] == []


def test_guest_packages_script_installs_only_missing_packages(tmp_path):
    """Run the script with fake dpkg-query and apt-get: present packages stay untouched."""
    from tests.process_guard_common import run_custody_subject_process

    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    log = tmp_path / "apt.log"
    (bin_dir / "dpkg-query").write_text(
        '#!/bin/sh\ncase "$3" in cmake|udev) exit 1;; esac\nprintf "install ok installed"\n',
        encoding="utf-8",
    )
    (bin_dir / "apt-get").write_text(
        f'#!/bin/sh\necho "$*" >> {log}\n', encoding="utf-8"
    )
    for tool in bin_dir.iterdir():
        tool.chmod(0o755)
    completed = run_custody_subject_process(
        ["sh", "-s"],
        input=trunk_loop.wsl_packages_script(),
        env={"PATH": f"{bin_dir}:/usr/bin:/bin"},
        capture_output=True,
        text=True,
        encoding="utf-8",
    )
    assert completed.returncode == 0, completed.stderr
    assert json.loads(completed.stdout) == {"installed": "udev"}
    assert log.read_text(encoding="utf-8").splitlines() == [
        "update",
        "install -y --no-install-recommends udev",
    ]


def test_guest_missing_uuid_mapping_refuses_on_ready_guest() -> None:
    class Transport:
        def shell_command(self, script: str) -> str:
            if "flock -n" in script:
                return ""
            raise RuntimeError(
                "Missing root filesystem UUID mapping: /dev/disk/by-uuid/ for /dev/sdd"
            )

        def wsl_root_command(self, script: str, *, timeout: int = 60) -> str:
            if "dpkg-query" in script:
                return '{"installed":""}'
            return '{"changed":false,"restart":false}'

    with pytest.raises(
        RuntimeError, match="Missing root filesystem UUID mapping: /dev/disk/by-uuid/"
    ):
        trunk_loop.provision_wsl_guest(host_named("molt-gate"), Transport())


@pytest.mark.skipif(os.name == "nt", reason="POSIX guest admission script")
def test_guest_uuid_admission_reports_the_actual_missing_mapping():
    from tests.process_guard_common import run_custody_subject_process

    class Transport:
        def shell_command(self, script):
            script = script.replace("$(cat /proc/1/comm)", "systemd")
            script = script.replace("udevadm settle --timeout=30", ":")
            script = script.replace("$(findmnt -nro SOURCE /)", "/dev/missing-root")
            script = script.replace("$(findmnt -nro UUID /)", "missing-root-uuid")
            result = run_custody_subject_process(
                ["bash", "-s"], input=script, text=True, capture_output=True
            )
            assert result.returncode == 2
            assert result.stdout == ""
            assert (
                "Missing root filesystem UUID mapping: /dev/disk/by-uuid/missing-root-uuid for /dev/missing-root"
                in result.stderr
            )
            raise RuntimeError(result.stderr)

    with pytest.raises(RuntimeError, match="Missing root filesystem UUID mapping"):
        trunk_loop.admit_wsl_guest(host_named("molt-gate"), Transport())


@pytest.mark.skipif(os.name == "nt", reason="POSIX configuration publication")
@pytest.mark.parametrize(
    "original",
    [
        "",
        "[network]\nhostname=gate\n",
        "[boot]\nsystemd=false\n[interop]\nenabled=true\n",
        "[boot]\n[network]\nhostname=gate\n",
        "[boot]\nsystemd=false\nsystemd=true\n",
        "[boot]\nsystemd=true\n[boot]\nsystemd=false\n",
        "[interop]\nappendWindowsPath=true\n[network]\nhostname=gate\n",
        "[interop]\nappendWindowsPath=false\nappendWindowsPath=true\n",
    ],
)
def test_guest_configuration_publication_preserves_settings_and_second_run_bytes(
    tmp_path, original
):
    from tests.process_guard_common import run_custody_subject_process

    config = tmp_path / "wsl.conf"
    # Run the real awk/publication script against an owned configuration file.
    # The OS prerequisites and PID 1 are external to this filesystem contract.
    script = trunk_loop.wsl_guest_configuration_script()
    script = script[script.index("config=/etc/wsl.conf") :]
    script = script.replace("/etc/wsl.conf", str(config)).replace(
        "/etc/.molt-wsl.conf.", str(tmp_path / ".molt-wsl.conf.")
    )
    script = script.replace("$(cat /proc/1/comm)", "systemd")
    if original:
        config.write_text(original, encoding="utf-8")
    first = run_custody_subject_process(
        ["bash", "-s"], input=script, text=True, capture_output=True
    )
    if (
        original.count("[boot]") > 1
        or original.count("systemd=") > 1
        or original.count("appendWindowsPath=") > 1
    ):
        assert first.returncode == 2
        assert "Ambiguous WSL guest declaration" in first.stderr
        assert config.read_text(encoding="utf-8") == original
        return
    assert first.returncode == 0, first.stderr
    published = config.read_bytes()
    assert b"systemd=true" in published
    # A Linux proof host never resolves a Windows binary through PATH.
    assert b"[interop]" in published and b"appendWindowsPath=false" in published
    assert all(
        line.encode() in published
        for line in original.splitlines()
        if not line.startswith(("systemd=", "appendWindowsPath="))
    )
    before = config.stat()
    second = run_custody_subject_process(
        ["bash", "-s"], input=script, text=True, capture_output=True
    )
    assert second.returncode == 0, second.stderr
    assert json.loads(second.stdout) == {"changed": False, "restart": False}
    assert config.read_bytes() == published
    assert config.stat().st_mtime_ns == before.st_mtime_ns


def test_wsl_root_transport_uses_stdin_and_only_the_inventoried_distro(monkeypatch):
    calls = []

    def run(argv, **kwargs):
        calls.append((argv, kwargs))
        return subprocess.CompletedProcess(argv, 0, '{"changed":true}', "")

    monkeypatch.setattr(cross_run, "_guarded_run", run)
    transport = cross_run.SSHTransport(host_named("molt-gate"))
    script = "printf '%s' \"a'b with spaces\""
    assert transport.wsl_root_command(script) == '{"changed":true}'
    argv, kwargs = calls[0]
    assert argv[-8:] == [
        "wsl.exe",
        "-d",
        "molt-gate",
        "--user",
        "root",
        "--",
        "bash",
        "-s",
    ]
    assert kwargs["input"] == script + "\n"


@pytest.mark.parametrize("over_gib", [1, 21])
def test_used_budget_refuses_before_disk_mutation(over_gib: int) -> None:
    # Used bytes plus one proof build, then the whole cap, overrun the budget.
    host = host_named("molt-gate")
    used_gib = host.wsl_disk_gb - host.proof_build_gb + over_gib

    class Transport:
        def windows_command(self, script):
            assert "Get-ChildItem" in script
            return json.dumps(
                {
                    "config": "[wsl2]\nmemory=24GB\nswap=4GB\nvmIdleTimeout=-1\n",
                    "disk_bytes": 1024**4,
                    "pending": False,
                }
            )

        def shell_command(self, script: str, **_kwargs: object) -> str:
            if "lsblk -bdno SIZE" in script:
                return str(1024**4)
            assert script.startswith("df -Pk / |")
            return str(used_gib * 1024**2)

    with pytest.raises(
        ValueError, match=f"used bytes.*exceeds {host.wsl_disk_gb} GiB disk budget"
    ):
        trunk_loop.admit_wsl_profile(host, Transport(), provision_disk=True)


def test_wsl_admission_runs_once_per_guest_state_and_headroom_every_run(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """A matching key skips the profile and guest checks; a new instance, a
    resize, a package change or an inventory edit re-admits; headroom is
    checked on every run."""
    host = host_named("molt-gate")
    admitted = []
    monkeypatch.setattr(
        trunk_loop,
        "admit_wsl_profile",
        lambda h, t, *, growth_bytes: admitted.append("profile"),
    )
    monkeypatch.setattr(
        trunk_loop, "admit_wsl_guest", lambda h, t: admitted.append("guest")
    )
    facts = {"instance": "boot/1", "size": str(1024**4), "stamps": "dpkg 1"}
    used = [0]
    stored: list[str] = []

    class Transport:
        def shell_command(self, script: str, **_kwargs: object) -> str:
            if "boot_id" in script:
                return "\n".join([*facts.values(), str(used[0]), *stored])
            stored[:] = [script.split("printf '%s\\n' ")[1].split()[0]]
            return ""

    def runs(h: cross_run.Host = host, growth: int | None = None) -> int:
        trunk_loop.admit_wsl_host(h, Transport(), growth_bytes=growth)
        return admitted.count("guest")

    assert runs() == 1
    assert runs() == 1
    for key, value in (("instance", "boot/2"), ("size", "1"), ("stamps", "dpkg 2")):
        facts[key] = value
        before = admitted.count("guest")
        assert runs() == before + 1
    assert runs(replace(host, wsl_memory_gb=8)) == 5
    used[0] = (host.wsl_disk_gb - 6) * 1024**2
    with pytest.raises(ValueError, match="exceeds"):
        runs()
    runs(growth=4 * 1024**3)
    used[0] = host.wsl_disk_gb * 1024**2
    with pytest.raises(ValueError, match="exceeds"):
        runs(growth=4 * 1024**3)
    runs(growth=0)


@pytest.mark.parametrize("pending", [False, True])
def test_wsl_disk_maintenance_requires_an_operator(pending: bool) -> None:
    host = host_named("molt-gate")
    cap = host.wsl_disk_gb * 1024**3

    class Transport:
        def windows_command(self, script: str) -> str:
            if script == "wsl.exe --version":
                return "WSL version: 3.0.3.0"
            assert "Get-ChildItem" in script
            return json.dumps(
                {
                    "config": "[wsl2]\nmemory=24GB\nswap=4GB\nvmIdleTimeout=-1\n",
                    "pending": pending,
                }
            )

        def shell_command(self, script: str) -> str:
            if "lsblk -bdno SIZE" in script:
                return str(cap if pending else 2 * cap)
            assert script.startswith("df -Pk / |")
            return str(2 * 1024**2)

    with pytest.raises(ValueError, match="finish WSL disk maintenance"):
        trunk_loop.admit_wsl_profile(host, Transport(), provision_disk=True)


def test_low_physical_space_refuses_before_install():
    class Transport:
        def shell_command(self, script: str, **_kwargs: object) -> str:
            assert script.startswith("$d=Get-PSDrive")
            return json.dumps({"free": 19 * 1024**3})

    with pytest.raises(ValueError, match="20 GiB proof headroom"):
        trunk_loop.provision_host(
            SimpleNamespace(inventory=cross_run.DEFAULT_INVENTORY, host="bat00"),
            transport=Transport(),
        )


@pytest.mark.parametrize(
    "memory,version,diagnostic",
    [
        (32, "WSL version: 3.0.3.0", "Windows settings change required"),
        (24, "WSL version: 3.0.2.0\nKernel version: 3.0.3.0", "reviewed WSL 3.0.3"),
    ],
)
def test_wsl_disk_mutation_refuses_unreviewed_profile_or_engine(
    memory, version, diagnostic
):
    class Transport:
        def windows_command(self, script):
            if "Get-ChildItem" in script:
                return json.dumps(
                    {
                        "config": f"[wsl2]\nmemory={memory}GB\nswap=4GB\nvmIdleTimeout=-1\n",
                        "pending": False,
                    }
                )
            assert script == "wsl.exe --version"
            return version

        def shell_command(self, script):
            if "lsblk -bdno SIZE" in script:
                return str(1024**4)
            assert script.startswith("df -Pk / |")
            return str(2 * 1024**2)

    with pytest.raises(ValueError, match=diagnostic):
        trunk_loop.admit_wsl_profile(
            host_named("molt-gate"), Transport(), provision_disk=True
        )


@pytest.mark.parametrize("wsl", [False, True])
def test_worker_capacity_admits_the_stage_checkout_and_tool_volume(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, wsl: bool
) -> None:
    from molt import disk_capacity, dx

    stage, checkout, tools = (
        tmp_path / name for name in ("stage", "checkout", "tools")
    )
    host = replace(
        host_named("molt-gate" if wsl else "molt-linux"),
        custody_root=str(tmp_path),
        proof_build_gb=40,
    )
    target = trunk_loop.slot_cargo_target(tmp_path.resolve(), 0)
    monkeypatch.setattr(dx, "canonical_toolchain_root", lambda *_args, **_kwargs: tools)

    def capacity(paths: object, **kwargs: object) -> None:
        assert set(paths) == {stage, checkout, tools, target} | (
            {Path("/mnt/c")} if wsl else set()
        )
        # The Windows drive's room credits the WSL image's own slack.
        assert (kwargs["measure_free_bytes"] is not None) is wsl
        assert kwargs["committed_bytes"] == (
            40 << 30
        ) + disk_capacity.scratch_budget_bytes({})
        assert disk_capacity.minimum_headroom_bytes(
            kwargs["env"]
        ) == disk_capacity.minimum_headroom_bytes({})
        raise RuntimeError("physical capacity refused")

    monkeypatch.setattr(disk_capacity, "build_capacity_shortfall", capacity)
    with pytest.raises(RuntimeError, match="physical capacity refused"):
        trunk_loop.require_worker_capacity(host, checkout, stage, target, {})


@pytest.mark.parametrize(
    ("tool", "setup"),
    [("wasm-opt", "provision_binaryen.py"), ("node", "tool_releases provision node")],
)
def test_worker_preflight_refuses_missing_tools_from_the_proof_manifest(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, tool: str, setup: str
) -> None:
    monkeypatch.setenv("MOLT_TARGET_ROOT", str(tmp_path))
    monkeypatch.setenv("MOLT_WASM_OPT", str(tmp_path / "missing"))
    with pytest.raises(ValueError, match=tool) as refusal:
        trunk_loop.check_worker_toolchains(
            trunk_loop._REPO_ROOT, (tool,), allow_split=False
        )
    assert setup in str(refusal.value)
    assert not list(tmp_path.iterdir())


def test_wsl_scripts_cross_windows_only_on_stdin(monkeypatch):
    transport = cross_run.SSHTransport(host_named("molt-gate"))
    calls = []

    def execute(argv, **kwargs):
        calls.append((argv, kwargs))
        return subprocess.CompletedProcess(
            argv, 0, stdout="literal result\n", stderr=""
        )

    monkeypatch.setattr(cross_run, "_guarded_run", execute)
    script = "printf '%s' \"apostrophe ' dollar $ slash \\\"\n"
    assert transport.shell_command(script) == "literal result"
    argv, kwargs = calls[0]
    assert argv[-6:] == ["wsl.exe", "-d", "molt-gate", "--", "bash", "-s"]
    assert script not in argv
    assert kwargs["input"] == script + "\n"


def test_wsl_transfer_preserves_binary_bytes_and_leaf_identity(tmp_path, monkeypatch):
    transport = cross_run.SSHTransport(host_named("molt-gate"))
    source = tmp_path / "source.bundle"
    payload = bytes(range(256)) * 4
    source.write_bytes(payload)
    calls = []

    def execute(argv, **kwargs):
        calls.append((argv, kwargs))
        if argv[-2] == "cat":
            return subprocess.CompletedProcess(argv, 0, stdout=payload, stderr=b"")
        with tarfile.open(fileobj=io.BytesIO(kwargs["input"])) as archive:
            assert archive.getnames() == ["source.bundle"]
            assert archive.extractfile("source.bundle").read() == payload
        return subprocess.CompletedProcess(argv, 0, stdout=b"", stderr=b"")

    monkeypatch.setattr(cross_run, "_guarded_run", execute)
    transport.push([source])
    destination = tmp_path / "collected.bundle"
    transport.pull("source.bundle", destination)
    assert destination.read_bytes() == payload
    assert all(kwargs["text"] is False for _, kwargs in calls)
    with pytest.raises(ValueError, match="literal stage filename"):
        transport.pull("../elsewhere", destination)


@pytest.mark.parametrize(
    "field,value",
    [
        ("wsl_vhdx", "E:\\Molt\\gate.vhdx"),
        ("wsl_distribution", "gate;echo"),
        ("wsl_disk_gb", 10),
        ("wsl_memory_gb", True),
        ("wsl_engine_version", "3.0"),
    ],
)
def test_inventory_rejects_invalid_wsl_custody(tmp_path, field, value):
    import tomllib

    # Mutate the real inventory at its serialization boundary, preserving siblings.
    text = cross_run.DEFAULT_INVENTORY.read_text(encoding="utf-8")
    hosts = tomllib.loads(text)["host"]
    current = next(host for host in hosts if "wsl_distribution" in host)[field]
    if isinstance(current, str):
        line = next(line for line in text.splitlines() if line.startswith(field + " ="))
        text = text.replace(line, field + " = " + json.dumps(value))
    else:
        text = text.replace(f"{field} = {current}", f"{field} = {str(value).lower()}")
    inventory = tmp_path / "hosts.toml"
    inventory.write_text(text, encoding="utf-8")
    with pytest.raises(ValueError, match="invalid WSL"):
        cross_run.parse_inventory(inventory)


def test_inventory_scopes_package_approval_to_a_wsl_guest(tmp_path):
    text = cross_run.DEFAULT_INVENTORY.read_text(encoding="utf-8")
    # bat00 is a Windows host, not a WSL guest: refused there.
    start = text.index('name = "bat00"')
    widened = text[:start] + "install_system_packages = true\n" + text[start:]
    inventory = tmp_path / "hosts.toml"
    inventory.write_text(widened, encoding="utf-8")
    with pytest.raises(ValueError, match="WSL gate guest only"):
        cross_run.parse_inventory(inventory)
    inventory.write_text(
        text.replace(
            "install_system_packages = true", 'install_system_packages = "yes"'
        ),
        encoding="utf-8",
    )
    with pytest.raises(ValueError, match="boolean approval"):
        cross_run.parse_inventory(inventory)


@pytest.mark.parametrize("install", [False, True])
def test_cargo_tools_install_only_the_pins_the_host_lacks(
    monkeypatch: pytest.MonkeyPatch, install: bool
) -> None:
    pinned = (("cargo-llvm-lines", "1.2.3"), ("cargo-modules", "4.5.6"))
    host = replace(host_named("molt-linux"), cargo_tools=pinned)
    installed = {"cargo-llvm-lines": "1.2.3", "cargo-modules": "4.5.5"}
    builds: list[list[str]] = []

    class Transport:
        def __init__(self, selected: cross_run.Host) -> None:
            assert selected is host

        def shell_command(self, script: str, *, timeout: int = 60) -> str:
            if "--list" in script:
                return "\n".join(
                    f"{tool} v{version}:\n    {tool}"
                    for tool, version in installed.items()
                )
            assert "flock -n" in script and "--locked" in script
            assert f"{host.custody_root}/cargo-tools" in script
            builds.append([tool for tool, _ in pinned if tool in script])
            installed["cargo-modules"] = "4.5.6"
            return ""

    monkeypatch.setattr(cross_run, "parse_inventory", lambda path: [host])
    monkeypatch.setattr(cross_run, "SSHTransport", Transport)
    if install:
        assert "cargo-modules 4.5.6" in trunk_loop.cargo_tools(host.name, install=True)
        assert builds == [["cargo-modules"]]
    else:
        with pytest.raises(ValueError, match="missing cargo-modules 4.5.6"):
            trunk_loop.cargo_tools(host.name, install=False)
        assert builds == []


def test_cargo_tools_refuse_an_approval_without_a_version(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    host = replace(host_named("molt-linux"), cargo_tools=(("cargo-modules", ""),))
    monkeypatch.setattr(cross_run, "parse_inventory", lambda path: [host])
    monkeypatch.setattr(
        cross_run, "SSHTransport", lambda _: pytest.fail("contacted the host")
    )
    with pytest.raises(ValueError, match="no pinned version for cargo-modules"):
        trunk_loop.cargo_tools(host.name, install=True)


def test_inventory_refuses_kernel_held_grants_where_a_run_has_no_lease(
    tmp_path: Path,
) -> None:
    """A landing on such a host ran beside the grants, and none counted it."""
    from molt.lease_cgroup import CustodyRefusal, CustodyRefused

    text = cross_run.DEFAULT_INVENTORY.read_text(encoding="utf-8")
    inventory = tmp_path / "hosts.toml"

    def says_cgroup(name: str) -> str:
        start = text.index(f'name = "{name}"')
        stated = text.index("memory_enforcement =", start)
        end = text.index("\n", stated)
        return text[:stated] + 'memory_enforcement = "cgroup"' + text[end:]

    inventory.write_text(says_cgroup("molt-gate"), encoding="utf-8")
    with pytest.raises(CustodyRefused, match="landing, postsubmit") as refused:
        cross_run.parse_inventory(inventory)
    assert refused.value.reason is CustodyRefusal.UNLEASED_PURPOSE
    inventory.write_text(says_cgroup("molt-linux"), encoding="utf-8")
    cross_run.parse_inventory(inventory)


def test_inventory_rejects_retired_python_contract(tmp_path):
    inventory = tmp_path / "hosts.toml"
    inventory.write_text(
        cross_run.DEFAULT_INVENTORY.read_text(encoding="utf-8")
        + '\npython = "/handmade/python"\n',
        encoding="utf-8",
    )
    with pytest.raises(ValueError, match="Python is owned by uv"):
        cross_run.parse_inventory(inventory)


def _fake_tool(path: Path, body: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text("#!/bin/sh\n" + body, encoding="utf-8")
    path.chmod(0o755)


def _user_uv(root: Path) -> Path:
    """The user's own uv, which another project on the host runs: provisioning
    must neither run nor replace it (bat00, 2026-11-04)."""
    user_uv = root / ".local/bin/uv"
    _fake_tool(
        user_uv,
        '[ "$*" = "--version" ] && { echo "uv 0.10.9 (user)"; exit 0; }\n'
        'printf "%s\\n" "user-uv $*" >> "$HOME/calls"\nexit 97\n',
    )
    return user_uv


@pytest.mark.parametrize("name", ["macmini", "molt-gate", "molt-linux"])
@pytest.mark.parametrize("doctor_error", [False, True])
@pytest.mark.skipif(os.name == "nt", reason="POSIX bootstrap script execution")
def test_existing_posix_install_does_no_bootstrap_work(tmp_path, name, doctor_error):
    from molt._python_release_generated import CPYTHON_RELEASES
    from molt.target_python_policy import SUPPORTED_TARGET_PYTHON_SHORT_VERSIONS
    from tests.process_guard_common import run_custody_subject_process

    root = tmp_path / "host"
    checkout = root / "molt-src"
    checkout.mkdir(parents=True)
    host = replace(host_named(name), custody_root=str(root), checkout=str(checkout))
    uv = Path(trunk_loop.host_uv(host))
    version = uv.parent.name
    commit = "c" * 40
    log = root / "calls"
    user_uv = _user_uv(root)
    for command in ("rustup", "git", "curl", "cc", "clang", "xcode-select"):
        _fake_tool(
            root / ".cargo/bin" / command,
            "exit 0\n"
            if command == "xcode-select"
            else f'printf "%s\\n" "{command} $*" >> "$HOME/calls"\n',
        )
    _fake_tool(
        uv,
        '[ -z "${UV_PROJECT_ENVIRONMENT:-}${VIRTUAL_ENV:-}${MOLT_VENV:-}" ] || exit 93\n'
        f'[ "$*" = "--version" ] && {{ echo "uv {version} (pinned)"; exit 0; }}\n'
        # Run the selected interpreter query. Fake only the installer and doctor.
        f'if [ "$3" = python ]; then shift 3; exec {shlex.quote(sys.executable)} "$@"; fi\n'
        'printf "%s\\n" "uv $*" >> "$HOME/calls"\n'
        + (
            'if [ "$*" = "run --locked molt doctor --json --strict" ]; then exit 7; fi\n'
            if doctor_error
            else ""
        ),
    )
    script = trunk_loop.provision_script(
        host,
        repository="https://example.test/repo.git",
        commit=commit,
    )
    env = dict(
        os.environ,
        HOME=str(root),
        # The user's shell finds their own uv first.
        PATH=f"{user_uv.parent}:{os.environ['PATH']}",
        UV_PROJECT_ENVIRONMENT="/foreign-image",
        VIRTUAL_ENV="/handmade",
        MOLT_VENV="/handmade",
    )
    for _ in range(2):
        result = run_custody_subject_process(
            ["/bin/sh"], input=script, text=True, capture_output=True, env=env
        )
        assert result.returncode == (7 if doctor_error else 0), result.stderr
    calls = log.read_text(encoding="utf-8").splitlines()
    pins = [
        ".".join(map(str, CPYTHON_RELEASES[v][:3]))
        for v in SUPPORTED_TARGET_PYTHON_SHORT_VERSIONS
    ]
    assert (
        calls
        == [
            f"git -C {checkout} fetch --no-tags -- https://example.test/repo.git {commit}",
            f"git -C {checkout} status --porcelain --untracked-files=no",
            f"git -C {checkout} checkout --quiet --detach {commit}",
            "rustup show active-toolchain",
            "uv sync --locked --group dev",
            "uv python install --no-bin " + " ".join(pins),
            "uv run --locked molt doctor --json --strict",
        ]
        * 2
    )


@pytest.mark.parametrize("has_command_line_tools", [True, False])
@pytest.mark.skipif(os.name == "nt", reason="POSIX bootstrap script execution")
def test_macos_provision_needs_no_package_manager_and_pins_uv(
    tmp_path, has_command_line_tools
):
    """2026-11-04: the Intel Mac mini has no Homebrew bottles (Tier 3) and ran
    uv 0.10.9. No proof cell needs CMake, so provision needs only the Command
    Line Tools, then installs the pinned uv in its own directory, beside the
    user's uv and never over it."""
    from tests.process_guard_common import run_custody_subject_process

    root = tmp_path / "host"
    checkout = root / "molt-src"
    checkout.mkdir(parents=True)
    host = replace(
        host_named("macmini"), custody_root=str(root), checkout=str(checkout)
    )
    uv = Path(trunk_loop.host_uv(host))
    version = uv.parent.name
    log = root / "calls"
    user_uv = _user_uv(root)
    before = user_uv.read_bytes()
    for command in ("rustup", "git", "curl", "cc", "sh", "xcode-select"):
        body = f'printf "%s\\n" "{command} $*" >> "$HOME/calls"\n'
        if command == "curl":
            body += 'for a; do last=$a; done; : > "$last"\n'
        if command == "xcode-select":
            body = "exit 0\n" if has_command_line_tools else "exit 2\n"
        if command == "sh":
            # The official installer, unmanaged: it writes only its directory.
            body += (
                'printf "%s\\n" "installer into $UV_UNMANAGED_INSTALL" >> "$HOME/calls"\n'
                'mkdir -p "$UV_UNMANAGED_INSTALL"\n'
                f"printf '#!/bin/sh\\necho \"uv {version} (pinned)\"\\n' "
                '> "$UV_UNMANAGED_INSTALL/uv"\n'
                'chmod +x "$UV_UNMANAGED_INSTALL/uv"\n'
            )
        _fake_tool(root / ".cargo/bin" / command, body)
    script = trunk_loop.provision_script(
        host,
        repository="https://example.test/repo.git",
        commit="c" * 40,
    )
    assert "brew" not in script and "cmake" not in script
    result = run_custody_subject_process(
        ["/bin/sh"],
        input=script,
        text=True,
        capture_output=True,
        env=dict(os.environ, HOME=str(root), PATH=f"{user_uv.parent}:/usr/bin:/bin"),
    )
    calls = log.read_text(encoding="utf-8").splitlines() if log.exists() else []
    assert not any(call.startswith("user-uv") for call in calls)
    assert user_uv.read_bytes() == before
    if not has_command_line_tools:
        assert result.returncode == 2
        assert "cc: run xcode-select --install" in result.stderr
        assert not any(call.startswith("curl ") for call in calls)
        return
    assert result.returncode == 0, result.stderr
    # No pinned uv yet, so the pinned official installer runs, into its directory.
    assert any(
        call.startswith("curl ") and f"astral.sh/uv/{version}/install.sh" in call
        for call in calls
    )
    assert f"installer into {uv.parent}" in calls
    assert uv.is_file()


@pytest.mark.skipif(os.name == "nt", reason="POSIX bootstrap script execution")
def test_provision_refuses_tracked_edits_before_checkout(tmp_path):
    """Doctor must judge the provisioned commit, never local edits carried
    across a checkout; provision never discards them either."""
    from tests.process_guard_common import run_custody_subject_process

    root = tmp_path / "host"
    checkout = root / "molt-src"
    checkout.mkdir(parents=True)
    host = replace(
        host_named("molt-gate"), custody_root=str(root), checkout=str(checkout)
    )
    uv = Path(trunk_loop.host_uv(host))
    _fake_tool(uv, f'echo "uv {uv.parent.name} (pinned)"\n')
    for command in ("rustup", "curl", "clang"):
        _fake_tool(root / ".cargo/bin" / command, "exit 0\n")
    _fake_tool(
        root / ".cargo/bin/git",
        'printf "%s\\n" "git $*" >> "$HOME/calls"\n'
        'case "$*" in *"status --porcelain"*) echo " M src/molt/cli/doctor.py";; esac\n',
    )
    script = trunk_loop.provision_script(
        host, repository="https://example.test/repo.git", commit="c" * 40
    )
    result = run_custody_subject_process(
        ["/bin/sh"],
        input=script,
        text=True,
        capture_output=True,
        env=dict(os.environ, HOME=str(root)),
    )
    assert result.returncode == 2
    assert "has tracked edits; provision never discards them" in result.stderr
    calls = (root / "calls").read_text(encoding="utf-8")
    assert "checkout --quiet --detach" not in calls


def test_provision_refuses_a_commit_origin_does_not_have(monkeypatch):
    class Transport:
        def shell_command(self, script: str, **_kwargs: object) -> str:
            if script.startswith(("df -Pk", "p=")):
                return str(30 * 1024**2)
            raise AssertionError("provision reached the host: " + script[:80])

    monkeypatch.setattr(
        trunk_loop,
        "checked",
        lambda argv: (
            ""
            if "for-each-ref" in argv
            else "c" * 40
            if "rev-parse" in argv
            else "https://github.com/adpena/molt.git"
        ),
    )
    with pytest.raises(ValueError, match="on no origin branch"):
        trunk_loop.provision_host(
            SimpleNamespace(
                inventory=cross_run.DEFAULT_INVENTORY, host="macmini", commit="HEAD"
            ),
            transport=Transport(),
        )


@pytest.mark.skipif(os.name == "nt", reason="POSIX executable bits")
def test_worker_refuses_a_path_that_selects_another_uv(tmp_path):
    pinned = tmp_path / "bootstrap/uv/0.0.0/uv"
    user = tmp_path / ".local/bin/uv"
    for executable in (pinned, user):
        _fake_tool(executable, "exit 0\n")
    trunk_loop.require_pinned_uv(
        f"{pinned.parent}{os.pathsep}{user.parent}", str(pinned), "macmini"
    )
    for path in (f"{user.parent}{os.pathsep}{pinned.parent}", str(tmp_path)):
        with pytest.raises(RuntimeError, match="not the pinned"):
            trunk_loop.require_pinned_uv(path, str(pinned), "macmini")


def test_source_bundle_reuses_objects_uploaded_to_an_older_checkout(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from tests.process_guard_common import run_custody_subject_process
    from tools.molt_dev_queue import LAST_GREEN_REF

    repo = tmp_path / "repo"
    repo.mkdir()
    worker = tmp_path / "worker"
    git = ["git", "-C", str(repo), "-c", "user.name=t", "-c", "user.email=t@t"]
    run_custody_subject_process([*git, "init", "-q"], check=True)

    def run(argv: list[str]) -> str:
        return run_custody_subject_process(
            argv, check=True, capture_output=True, text=True, encoding="utf-8"
        ).stdout.strip()

    commits = []
    for message in ("first", "second", "third", "fourth"):
        run([*git, "commit", "-q", "--allow-empty", "-m", message])
        commits.append(run([*git, "rev-parse", "HEAD"]))
        run([*git, "branch", message])
        if message == "first":
            run(["git", "clone", "-q", "--no-local", str(repo), str(worker)])
    first, second, third, fourth = commits
    run([*git, "update-ref", LAST_GREEN_REF, second])
    host = replace(host_named("macmini"), checkout=str(worker))
    transport = SimpleNamespace(shell_command=run)
    monkeypatch.setattr(trunk_loop, "remote_argv", lambda _host, argv: argv)
    assert trunk_loop.source_bundle_base(repo, host, transport, fourth) == first

    for ref, donor, expected in (
        ("second", first, second),
        ("third", second, third),
        ("fourth", third, None),
    ):
        bundle = tmp_path / (ref + ".bundle")
        run([*git, "bundle", "create", str(bundle), ref, "^" + donor])
        run(["git", "-C", str(worker), "bundle", "verify", str(bundle)])
        run(["git", "-C", str(worker), "bundle", "unbundle", str(bundle)])
        assert run(["git", "-C", str(worker), "rev-parse", "HEAD"]) == first
        assert trunk_loop.source_bundle_base(repo, host, transport, fourth) == expected


@pytest.mark.skipif(os.name == "nt", reason="POSIX farm shell")
def test_prepare_checkouts_adds_both_worktrees_and_returns_the_description(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    import shlex
    import shutil

    from tests.process_guard_common import run_custody_subject_process

    # The host's global Git config (signing, hooks) is not the subject.
    env = {**os.environ, "GIT_CONFIG_GLOBAL": os.devnull}

    def run(
        argv: list[str], *, check: bool = False, timeout: float | None = None
    ) -> subprocess.CompletedProcess:
        return run_custody_subject_process(
            argv,
            check=check,
            timeout=timeout,
            env=env,
            capture_output=True,
            text=True,
            encoding="utf-8",
        )

    repo, worker, stage = (tmp_path / name for name in ("repo", "worker", "stage"))
    stage.mkdir()
    git = ["git", "-C", str(repo), "-c", "user.name=t", "-c", "user.email=t@t"]
    run(["git", "init", "-q", str(repo)], check=True)
    run([*git, "commit", "-q", "--allow-empty", "-m", "old"], check=True)
    run(["git", "clone", "-q", "--no-local", str(repo), str(worker)], check=True)
    run([*git, "commit", "-q", "--allow-empty", "-m", "new"], check=True)
    old, new = (
        run([*git, "rev-parse", ref], check=True).stdout.strip()
        for ref in ("HEAD~1", "HEAD")
    )
    bundle = tmp_path / "source.bundle"
    run([*git, "bundle", "create", str(bundle), "HEAD", "^" + old], check=True)

    class Transport:
        def push(self, paths):
            for path in paths:
                shutil.copy(path, stage / path.name)

        def remote_path(self, name):
            return str(stage / name)

        def shell_command(self, script, *, timeout=60):
            proc = run(["bash", "-c", script], timeout=timeout)
            if proc.returncode:
                raise RuntimeError(proc.stderr)
            return proc.stdout

    monkeypatch.setattr(trunk_loop, "remote_argv", lambda _host, argv: shlex.join(argv))
    host = replace(host_named("macmini"), checkout=str(worker))
    subject, control = tmp_path / "s", tmp_path / "c"
    # A historical publication is the subject. The named controller is newer
    # and only its bundle brings the commit the host lacks.
    described = trunk_loop.prepare_checkouts(
        host,
        Transport(),
        bundle,
        old,
        new,
        str(subject),
        str(control),
        then="echo noise; git -C {} rev-parse HEAD".format(shlex.quote(str(subject))),
    )
    assert described == old
    for path, commit in ((subject, old), (control, new)):
        head = run(["git", "-C", str(path), "rev-parse", "HEAD"], check=True)
        assert head.stdout.strip() == commit
    # A failed registration stops the script before the run can start.
    with pytest.raises(RuntimeError):
        trunk_loop.prepare_checkouts(
            host,
            Transport(),
            None,
            new,
            "0" * 40,
            str(tmp_path / "s2"),
            str(tmp_path / "c2"),
            then="echo started",
        )
    with pytest.raises(trunk_loop.NoDescription):
        trunk_loop.prepare_checkouts(
            host,
            Transport(),
            None,
            new,
            old,
            str(tmp_path / "s3"),
            str(tmp_path / "c3"),
            then="true",
        )


@pytest.mark.skipif(sys.platform != "linux", reason="Linux farm flock")
def test_prepare_checkouts_holds_the_worktree_registry_on_a_linux_host(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """``git worktree add`` writes a null HEAD first, and a sibling's walk of
    all refs dies on it (2026-12-24: a base replay was refused as "not
    connected"). Each add holds the registry. The run that follows does not.
    Each removal at retirement holds it again."""
    import shutil

    from tests.process_guard_common import run_custody_subject_process

    env = {**os.environ, "GIT_CONFIG_GLOBAL": os.devnull}

    def run(argv: list[str]) -> subprocess.CompletedProcess:
        return run_custody_subject_process(
            argv,
            check=True,
            timeout=120,
            env=env,
            capture_output=True,
            text=True,
            encoding="utf-8",
        )

    repo, seen = tmp_path / "repo", tmp_path / "seen"
    git = ["git", "-C", str(repo), "-c", "user.name=t", "-c", "user.email=t@t"]
    run(["git", "init", "-q", str(repo)])
    run([*git, "commit", "-q", "--allow-empty", "-m", "only"])
    commit = run([*git, "rev-parse", "HEAD"]).stdout.strip()
    probe = "if flock -n {} true; then echo free; else echo held; fi >> {}".format(
        shlex.quote(str(repo)), shlex.quote(str(seen))
    )
    hook = repo / ".git" / "hooks" / "post-checkout"
    hook.parent.mkdir(exist_ok=True)
    hook.write_text("#!/bin/sh\n" + probe + "\n", encoding="utf-8")
    hook.chmod(0o755)

    class Transport:
        def shell_command(self, script: str, *, timeout: int = 60) -> str:
            return run(["bash", "-c", script]).stdout

    monkeypatch.setattr(trunk_loop, "remote_argv", lambda _host, argv: shlex.join(argv))
    host = replace(host_named("molt-linux"), checkout=str(repo))
    described = trunk_loop.prepare_checkouts(
        host,
        Transport(),
        None,
        commit,
        commit,
        str(tmp_path / "s"),
        str(tmp_path / "c"),
        then=probe + "\necho described",
    )
    assert described == "described"
    assert seen.read_text(encoding="utf-8").split() == ["held", "held", "free"]

    # ``git worktree remove`` runs no hook, so a ``git`` in front probes there.
    front = tmp_path / "bin"
    front.mkdir()
    (front / "git").write_text(
        '#!/bin/sh\ncase "$*" in *"worktree remove"*) {} ;; esac\nexec {} "$@"\n'.format(
            probe, shlex.quote(shutil.which("git") or "git")
        ),
        encoding="utf-8",
    )
    (front / "git").chmod(0o755)
    env["PATH"] = str(front) + os.pathsep + env["PATH"]
    trees = [(str(tmp_path / "s"), commit), (str(tmp_path / "c"), commit)]
    run(["bash", "-c", trunk_loop.worktree_retirement_script(host, trees)])
    assert seen.read_text(encoding="utf-8").split()[3:] == ["held", "held"]
    assert not (tmp_path / "s").exists() and not (tmp_path / "c").exists()


def test_farm_hosts_run_no_command_that_needs_a_runner_image_toolchain():
    """`hosted-*` toolchains (the GitHub runner image's CMake and clang-cl) do not
    exist on farm hosts, so provisioning never installs them: no farm host may be
    assigned a command that declares one (2026-11-04 review of the farm
    prerequisites; portability.headers.windows is such a command)."""
    import tomllib

    plan = tomllib.loads(
        (cross_run.DEFAULT_INVENTORY.parent / "proof_plan.toml").read_text(
            encoding="utf-8"
        )
    )
    toolchains = {
        command["id"]: set(command.get("toolchains", ())) for command in plan["command"]
    }
    inventory = cross_run.parse_inventory(cross_run.DEFAULT_INVENTORY)
    hosts = inventory.values() if isinstance(inventory, dict) else inventory
    checked = 0
    for host in hosts:
        for cell in host.proof_cells:
            assert cell in toolchains, f"{host.name}: unknown command {cell}"
            hosted = sorted(t for t in toolchains[cell] if t.startswith("hosted-"))
            assert not hosted, f"{host.name} runs {cell}, which needs {hosted}"
            checked += 1
    assert checked >= 4
    assert any(
        t.startswith("hosted-") for t in toolchains["portability.headers.windows"]
    )

#!/usr/bin/env python3
"""Run exact-source proof-plan commands on an inventoried farm host.

Stage 1: explicit run/collect; no scheduler, ledger mutation or automatic revert.
See docs/design/trunk_loop.md. The controller and tested commit are independent
identities: an older main is never modified to install this runner.
"""

from __future__ import annotations

import argparse
import atexit
import contextlib
from contextlib import chdir
from dataclasses import asdict, dataclass, fields
from datetime import UTC, datetime, timedelta
import hashlib
import json
import os
from pathlib import Path, PurePosixPath, PureWindowsPath
import re
import shlex
import subprocess
import sys
import time
import traceback
from collections.abc import Callable, Iterator, Mapping
from enum import StrEnum
from types import FrameType, MappingProxyType
from typing import TYPE_CHECKING, Final, NamedTuple, NoReturn, TypedDict
import zipfile

_REPO_ROOT = Path(__file__).resolve().parents[1]
if str(_REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(_REPO_ROOT))

from tools.import_file import bind_repository_imports  # noqa: E402

bind_repository_imports(__file__)

from tools.proof_receipts import SourceTreeState  # noqa: E402

if TYPE_CHECKING:
    from molt.file_locks import _FileLockHandle
    from tools import cross_run

# v4: the record's host snapshot carries gate_purposes and lima_vm, not
# default_gate. A controller reads only its own schema's records: another
# version's host snapshot does not construct its Host.
SCHEMA = "molt.trunk-run.v4"


class RunState(StrEnum):
    """A remote run's lifecycle in run.json (docs/design/state_machines.md)."""

    PREPARING = "preparing"  # record written; stage and checkouts being prepared
    LAUNCHED = "launched"  # the launcher acknowledged a worker
    COLLECTED = "collected"  # terminal receipt checked and evidence retained
    VANISHED = "vanished"  # the worker is gone and published no receipt
    ABANDONED = "abandoned"  # start failed before any launch was attempted
    CANCELLED = "cancelled"  # its owner stopped it; the worker tree was stopped


# PREPARING -> COLLECTED: the launch acknowledgement was lost, yet the worker
# ran and published its terminal receipt. Terminal states have no exits.
RUN_TRANSITIONS: Final[Mapping[RunState, frozenset[RunState]]] = MappingProxyType(
    {
        RunState.PREPARING: frozenset(
            {RunState.LAUNCHED, RunState.ABANDONED, RunState.COLLECTED}
        ),
        RunState.LAUNCHED: frozenset(
            {RunState.COLLECTED, RunState.VANISHED, RunState.CANCELLED}
        ),
        RunState.COLLECTED: frozenset(),
        RunState.VANISHED: frozenset(),
        RunState.ABANDONED: frozenset(),
        RunState.CANCELLED: frozenset(),
    }
)


class TerminalStatus(StrEnum):
    """How a run or a remote landing closed: the worker's terminal.json and the
    landing receipt.json share this vocabulary."""

    SUCCESS = "success"
    FAILURE = "failure"  # a selected proof failed for its own reason
    INFRASTRUCTURE = "infrastructure"  # the run stopped before a verdict


class InvalidRunTransition(RuntimeError):
    """A run record was asked to take an edge its lifecycle does not have."""


def transition(record: dict, target: RunState, **fields: object) -> None:
    """Move ``record`` to ``target`` with ``fields``, or refuse the edge."""
    current = RunState(record["state"])
    if target not in RUN_TRANSITIONS[current]:
        raise InvalidRunTransition(
            f"{record.get('run_id')}: {current} -> {target} is not a run transition"
        )
    record.update(state=target.value, **fields)


def failure_text(exc: BaseException) -> str:
    return f"{type(exc).__name__}: {exc}"


def authorities():
    from tools import cross_run

    return cross_run


def write_json(path: Path, payload: object) -> None:
    from molt.exact_json import write_exact

    write_exact(path, payload)


def digest(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def ps(value: str) -> str:
    if "\0" in value:
        raise ValueError("PowerShell argument contains NUL")
    return "'" + value.replace("'", "''") + "'"


def uv_python(uv: str, *argv: str) -> list[str]:
    return [uv, "run", "--no-project", "python", "-B", *argv]


def checkout_python(uv: str, *argv: str) -> list[str]:
    # Policy and launcher startup need the checkout's Python dependencies.
    # The shared environment installs those without building Molt itself.
    return uv_python(uv, "tools/venv_exec.py", "python", "-B", *argv)


def bootstrap_uv(custody_root: str, *, windows: bool) -> str:
    """The farm host's pinned uv: the official installer's binary, alone in a
    directory named by its version under the host's custody root.

    Never the user-global ``~/.local/bin/uv``. Other projects on a farm host run
    that binary, and Molt must not replace their tool; on Windows a running
    ``uv.exe`` cannot be replaced at all (bat00, 2026-11-04). A new pin installs
    beside the old one, so provisioning never replaces a running uv. Farm
    commands name this path; a CIM-created Windows worker inherits the user's
    registry PATH, not the SSH session's, so a bare ``uv`` would select the
    user's binary.
    """
    from molt.tool_releases import tool_release

    version = tool_release("uv", _REPO_ROOT).version
    path_type = PureWindowsPath if windows else PurePosixPath
    executable = "uv.exe" if windows else "uv"
    return str(path_type(custody_root) / "bootstrap" / "uv" / version / executable)


def host_uv(host) -> str:
    return bootstrap_uv(host.custody_root, windows=host.is_windows)


def require_pinned_uv(path: str, pinned: str, host_name: str) -> None:
    """Refuse before testing unless ``path`` selects the host's pinned uv:
    proof commands run ``uv`` by name."""
    import shutil

    resolved = shutil.which("uv", path=path)
    if resolved is None or os.path.normcase(
        os.path.abspath(resolved)
    ) != os.path.normcase(pinned):
        raise RuntimeError(
            f"PATH selects uv {resolved!r}, not the pinned {pinned}; run: "
            f"tools/trunk_loop.py provision --host {host_name} --commit <commit>"
        )


# The apt packages the documented Linux workflow needs (docs/getting-started.md).
# No farm cell declares system CMake (proof-plan toolchains): Cargo builds take
# AWS-LC's cc builder (molt.cargo_execution_policy refuses its CMake builder), and
# only LLVM source bootstrap uses system CMake, checking at the point of use.
LINUX_SYSTEM_PACKAGES = (
    "git",
    "curl",
    "clang",
    "lld",
    "build-essential",
    "valgrind",
)
# A WSL gate guest also runs systemd and udev for root UUID admission (HF-761).
WSL_GUEST_PACKAGES = (*LINUX_SYSTEM_PACKAGES, "systemd", "systemd-sysv", "udev")


def provision_script(host, *, repository: str, commit: str) -> str:
    """The documented local workflow at ``commit``, with report-only system
    prerequisites.

    Official user installers own their binaries; uv owns Python and the lock.
    Never import Molt before uv has resolved the project's dependencies. ``uv``
    The official installer places the pinned uv at ``host_uv(host)``, never in
    the user's own install directory.
    Doctor and ``uv sync`` run at ``commit``: a fetch alone leaves the checkout
    at whatever commit it held, and doctor then judges stale code (macmini,
    2026-11-04).
    """
    if re.fullmatch(r"[0-9a-f]{40}", commit) is None:
        raise ValueError("provision needs a full commit id")
    from molt.tool_releases import tool_release

    uv = host_uv(host)
    uv_version = tool_release("uv", _REPO_ROOT).version
    checkout = host.checkout
    if host.is_windows and not (host.target or "").startswith("x86_64-"):
        # The vswhere query below names the x64 MSVC component; an ARM64 host
        # needs config/llvm_toolchain_arches.toml's ARM64 component.
        raise ValueError(f"{host.name}: Windows farm hosts are x86_64 only")
    if host.is_windows:
        return f"""$ErrorActionPreference='Stop'
$env:UV_PROJECT_ENVIRONMENT=$null
$env:VIRTUAL_ENV=$null
$env:MOLT_VENV=$null
# The public repository needs no credentials: a prompt fails instead of hanging
# (bat00, 2026-11-04: a fetch through the user's SSH key waited forever).
$env:GIT_TERMINAL_PROMPT='0'
$env:GIT_SSH_COMMAND='ssh -o BatchMode=yes'
$env:PATH={ps(str(PureWindowsPath(uv).parent) + ";")} + "$env:USERPROFILE\\.cargo\\bin;$env:PATH"
$uv={ps(uv)}
if (-not (Get-Command git -ErrorAction SilentlyContinue)) {{ throw 'Missing system prerequisite git; run: winget install --id Git.Git' }}
# Builds select MSVC through vswhere and build their own environment
# (molt.platform_toolchain.visual_studio_installation); no developer shell is
# needed. This mirrors that query because Molt is not importable before uv sync.
$vswhere=Join-Path ${{env:ProgramFiles(x86)}} 'Microsoft Visual Studio\\Installer\\vswhere.exe'
if (-not (Test-Path -LiteralPath $vswhere) -or @(& $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath).Count -ne 1) {{
 throw 'Missing MSVC Build Tools; run: winget install --id Microsoft.VisualStudio.2022.BuildTools --override "--wait --passive --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"'
}}
# The pinned uv in its own versioned directory (the toolchain contract pins it).
# UV_UNMANAGED_INSTALL: that directory only, no PATH edit, no self-updater.
if (-not (Test-Path -LiteralPath $uv) -or ((& $uv --version) -split ' ')[1] -ne {ps(uv_version)}) {{
 $env:UV_UNMANAGED_INSTALL={ps(str(PureWindowsPath(uv).parent))}
 Invoke-RestMethod https://astral.sh/uv/{uv_version}/install.ps1 | Invoke-Expression
 Remove-Item Env:UV_UNMANAGED_INSTALL
 if (-not (Test-Path -LiteralPath $uv) -or ((& $uv --version) -split ' ')[1] -ne {ps(uv_version)}) {{ throw {ps("uv: the official installer did not place the pinned " + uv_version + " at " + uv)} }}
}}
if (-not (Get-Command rustup -ErrorAction SilentlyContinue)) {{
 $installer=Join-Path $env:TEMP ('molt-rustup-'+[guid]::NewGuid().ToString('N')+'.exe')
 try {{
  Invoke-WebRequest https://win.rustup.rs/x86_64 -OutFile $installer
  & $installer -y --no-modify-path --default-toolchain none
  $installExit=$LASTEXITCODE
 }} finally {{
  if (Test-Path -LiteralPath $installer) {{ Remove-Item -LiteralPath $installer }}
 }}
 if ($installExit) {{ exit $installExit }}
}}
if (-not (Test-Path -LiteralPath {ps(checkout)})) {{
 New-Item -ItemType Directory -Force -Path {ps(host.custody_root)} | Out-Null
 & git clone -- {ps(repository)} {ps(checkout)}
 if ($LASTEXITCODE) {{ exit $LASTEXITCODE }}
}} else {{
 & git -C {ps(checkout)} fetch --no-tags -- {ps(repository)} {commit}
 if ($LASTEXITCODE) {{ exit $LASTEXITCODE }}
}}
if (& git -C {ps(checkout)} status --porcelain --untracked-files=no) {{ throw {ps(checkout + " has tracked edits; provision never discards them")} }}
& git -C {ps(checkout)} checkout --quiet --detach {commit}
if ($LASTEXITCODE) {{ exit $LASTEXITCODE }}
Set-Location -LiteralPath {ps(checkout)}
& rustup show active-toolchain
if ($LASTEXITCODE) {{ exit $LASTEXITCODE }}
& $uv sync --locked --group dev
if ($LASTEXITCODE) {{ exit $LASTEXITCODE }}
& $uv run --locked molt doctor --json --strict
if ($LASTEXITCODE) {{ exit $LASTEXITCODE }}
"""
    macos = host.os == authorities().HostOS.MACOS
    # Each missing tool names its own fix, so the message never asks for an
    # install the host already has.
    fixes = (
        {"cc": "xcode-select --install", "git": "xcode-select --install"}
        if macos
        else {
            tool: "sudo apt-get update && sudo apt-get install "
            + " ".join(LINUX_SYSTEM_PACKAGES)
            for tool in ("git", "curl", "clang")
        }
    )
    checks = "\n".join(
        (
            # /usr/bin/cc and /usr/bin/git are shims that exist without the
            # Command Line Tools; xcode-select -p is the real presence test.
            "xcode-select -p >/dev/null 2>&1 || missing_fix "
            if macos and tool in ("cc", "git")
            else f"command -v {tool} >/dev/null || missing_fix "
        )
        + shlex.quote(f"{tool}: run {fix}")
        for tool, fix in fixes.items()
    )
    # The owner approves package installation per host (its inventory record).
    return f"""set -eu
unset UV_PROJECT_ENVIRONMENT VIRTUAL_ENV MOLT_VENV
# The public repository needs no credentials: a prompt fails instead of hanging
# (bat00, 2026-11-04: a fetch through the user's SSH key waited forever).
export GIT_TERMINAL_PROMPT=0 GIT_SSH_COMMAND='ssh -o BatchMode=yes'
{posix_path_head(host)}
uv={shlex.quote(uv)}
missing=""
missing_fix() {{ missing="$missing
 $1"; }}
{checks}
if test -n "$missing"; then
 printf 'Missing system prerequisites:%s\n' "$missing" >&2
 exit 2
fi
# The pinned uv in its own versioned directory: an older uv cannot install the
# pinned Python patch release ("No interpreter found"). UV_UNMANAGED_INSTALL:
# that directory only, no PATH or profile edit, no self-updater.
if ! test -x "$uv" || test "$("$uv" --version | cut -d' ' -f2)" != {shlex.quote(uv_version)}; then
 installer=$(mktemp)
 trap 'rm -f "$installer"' EXIT
 curl -LsSf https://astral.sh/uv/{uv_version}/install.sh -o "$installer"
 UV_UNMANAGED_INSTALL={shlex.quote(str(PurePosixPath(uv).parent))} sh "$installer"
 rm "$installer"
 test -x "$uv" && test "$("$uv" --version | cut -d' ' -f2)" = {shlex.quote(uv_version)} || {{ echo {shlex.quote("uv: the official installer did not place the pinned " + uv_version + " at " + uv)} >&2; exit 2; }}
fi
if ! command -v rustup >/dev/null; then
 installer=$(mktemp)
 trap 'rm -f "$installer"' EXIT
 curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs -o "$installer"
 sh "$installer" -y --no-modify-path --default-toolchain none
 rm "$installer"
fi
mkdir -p {shlex.quote(host.custody_root)}
if test -e {shlex.quote(checkout)}; then
 git -C {shlex.quote(checkout)} fetch --no-tags -- {shlex.quote(repository)} {commit}
else
 git clone -- {shlex.quote(repository)} {shlex.quote(checkout)}
fi
test -z "$(git -C {shlex.quote(checkout)} status --porcelain --untracked-files=no)" || {{ echo {shlex.quote(checkout + " has tracked edits; provision never discards them")} >&2; exit 2; }}
git -C {shlex.quote(checkout)} checkout --quiet --detach {commit}
cd {shlex.quote(checkout)}
rustup show active-toolchain
"$uv" sync --locked --group dev
"$uv" run --locked molt doctor --json --strict
"""


def wsl_profile_script(host) -> str:
    """Read registered backing-disk identity and the Windows VM profile."""
    return f"""$ErrorActionPreference='Stop'
$key=Get-ChildItem HKCU:\\Software\\Microsoft\\Windows\\CurrentVersion\\Lxss | Where-Object {{ (Get-ItemProperty $_.PSPath).DistributionName -eq {ps(host.wsl_distribution)} }}
if (@($key).Count -ne 1) {{ throw 'WSL distribution identity is ambiguous' }}
$base=(Get-ItemProperty $key.PSPath).BasePath
$actual=[IO.Path]::Combine($base,'ext4.vhdx')
if ($actual -cne {ps(host.wsl_vhdx)}) {{ throw "WSL backing disk changed: $actual" }}
$config=[IO.File]::ReadAllText((Join-Path $env:USERPROFILE '.wslconfig'))
$pending=Join-Path $base '.molt-disk-maintenance'
if ((Test-Path -LiteralPath $pending) -and ([IO.File]::ReadAllText($pending) -cne 'molt.wsl-disk-maintenance.v1')) {{ throw 'Unknown WSL disk maintenance state' }}
[pscustomobject]@{{config=$config;vhdx=$actual;pending=(Test-Path -LiteralPath $pending)}} | ConvertTo-Json -Compress
"""


def admit_wsl_profile(host, transport, *, provision_disk: bool = False) -> dict:
    profile = json.loads(transport.windows_command(wsl_profile_script(host)))
    # A shrunk filesystem can still inhabit an oversized VHD. Query the root
    # block device, independently of both filesystem size and physical free space.
    profile["disk_bytes"] = int(
        transport.shell_command(
            'set -eu\nroot_device=$(findmnt -nro SOURCE /)\nlsblk -bdno SIZE "$root_device"'
        )
    )
    import configparser

    config = configparser.ConfigParser()
    config.read_string(profile["config"])
    expected = {
        "memory": f"{host.wsl_memory_gb}GB",
        "swap": f"{host.wsl_swap_gb}GB",
        "vmIdleTimeout": "-1",
    }
    changes = [
        f"{k}={v}"
        for k, v in expected.items()
        if config.get("wsl2", k, fallback=None) != v
    ]
    if changes:
        raise ValueError(
            "Windows settings change required; return to integrator before applying host profile: "
            + "; ".join(changes)
            + f" (observed disk bytes={profile['disk_bytes']}, budget GiB={host.wsl_disk_gb})"
        )
    used = int(transport.shell_command("df -Pk / | tail -1 | awk '{print $3}'")) * 1024
    budget = host.wsl_disk_gb * 1024**3
    profile["used_bytes"] = require_wsl_headroom(host, used)
    if profile["disk_bytes"] != budget or profile["pending"]:
        if not provision_disk:
            raise ValueError(
                f"{host.name}: disk cap differs; run trunk_loop.py provision --host {host.name}"
            )
        # The reviewed WSL engine shrinks ext4 before its VHDX (see the owning
        # design). Refuse unknown implementations rather than probing by mutation.
        reviewed = str(host.wsl_engine_version)
        version = transport.windows_command("wsl.exe --version").replace("\0", "")
        if not re.fullmatch(
            rf".*:\s*{re.escape(reviewed)}(?:\.0)?\s*",
            version.splitlines()[0] if version else "",
        ):
            raise ValueError(
                f"disk provisioning requires the reviewed WSL {reviewed} implementation "
                f"(tools/cross_hosts.toml wsl_engine_version for {host.name})"
            )
        name = ps(host.wsl_distribution)
        pending = ps(
            str(PureWindowsPath(host.wsl_vhdx).parent / ".molt-disk-maintenance")
        )
        stopped = (
            f"& wsl.exe --terminate {name}\nif ($LASTEXITCODE) {{ exit $LASTEXITCODE }}\n"
            "$running=@(& wsl.exe --list --running --quiet)\n"
            "if ($LASTEXITCODE) { exit $LASTEXITCODE }\n"
            "$running=@($running | ForEach-Object { ($_.Replace([string][char]0,'')).Trim() } | Where-Object { $_ })\n"
            "if ($running.Count) { throw ('Other WSL distributions are running; cannot release the VM for disk maintenance: '+($running -join ', ')) }\n"
            # vmIdleTimeout=-1 retains the VM's internal disk attachment even
            # after termination. Release only an idle VM with no running distro.
            "& wsl.exe --shutdown\nif ($LASTEXITCODE) { exit $LASTEXITCODE }"
        )
        # Do not interrupt an existing farm proof in any worker slot
        # (`_acquire_worker_slot`). Only this distro is stopped; an idle VM
        # release is refused if another distribution is running.
        transport.shell_command(worker_slots_idle_script(host.remote_dir))
        if profile["disk_bytes"] != budget:
            transport.windows_command(
                f"$ErrorActionPreference='Stop'\n"
                f"[IO.File]::WriteAllText({pending},'molt.wsl-disk-maintenance.v1')\n"
                f"{stopped}\n"
                f"& wsl.exe --manage {name} --resize {host.wsl_disk_gb}GB\n"
                "if ($LASTEXITCODE) { exit $LASTEXITCODE }",
                timeout=900,
            )
        transport.windows_command(
            f"$ErrorActionPreference='Stop'\n& wsl.exe -d {name} --user root -- fstrim -av\n"
            "if ($LASTEXITCODE) { exit $LASTEXITCODE }\n"
            f"{stopped}\n"
            f"& wsl.exe --manage {name} --compact\nif ($LASTEXITCODE) {{ exit $LASTEXITCODE }}\n"
            f"Remove-Item -LiteralPath {pending} -ErrorAction Stop",
            timeout=900,
        )
        return admit_wsl_profile(host, transport)
    return profile


def wsl_packages_script() -> str:
    """Install only the missing declared guest packages; report what it installed."""
    packages = " ".join(shlex.quote(package) for package in WSL_GUEST_PACKAGES)
    return f"""set -eu
missing=""
for package in {packages}; do
 dpkg-query -W -f='${{Status}}' "$package" 2>/dev/null | grep -q 'install ok installed' || missing="$missing $package"
done
if test -n "$missing"; then
 export DEBIAN_FRONTEND=noninteractive
 apt-get update >&2
 apt-get install -y --no-install-recommends $missing >&2
fi
printf '{{"installed":"%s"}}\\n' "$(echo $missing)"
"""


def wsl_guest_configuration_script() -> str:
    """Preserve other guest settings; publish only changed declarations.

    The guest owns two declarations: `[boot] systemd=true` (root UUID
    admission, HF-761) and `[interop] appendWindowsPath=false`, so a Linux
    proof host never resolves a Windows binary through PATH (Windows npm
    answered a Linux config probe with a C:\\ path, 2026-11-29). Interop
    itself stays on: the farm reaches the guest through wsl.exe.
    """
    return r"""set -eu
test -x /usr/lib/systemd/systemd && test /sbin/init -ef /usr/lib/systemd/systemd && command -v udevadm >/dev/null || {
 echo 'molt-gate requires the systemd, systemd-sysv and udev system prerequisites' >&2; exit 2;
}
config=/etc/wsl.conf
test ! -L "$config" || { echo 'Refusing symlink /etc/wsl.conf' >&2; exit 2; }
test ! -e "$config" || test -f "$config" || { echo 'Refusing non-file /etc/wsl.conf' >&2; exit 2; }
input=/dev/null
test ! -e "$config" || input="$config"
temp=$(mktemp /etc/.molt-wsl.conf.XXXXXX)
trap 'rm -f "$temp"' EXIT
if test -f "$config"; then cp -p -- "$config" "$temp"; else chmod 644 "$temp"; fi
awk '
 BEGIN {
   n = split("boot:systemd:systemd=true interop:appendwindowspath:appendWindowsPath=false", spec, " ")
   for (i = 1; i <= n; i++) { split(spec[i], part, ":"); sec[i] = part[1]; key[i] = part[2]; line[i] = part[3] }
 }
 function flush(   i) { for (i = 1; i <= n; i++) if (sec[i] == cur && !set[i]) { print line[i]; set[i] = 1 } }
 /^[[:space:]]*\[/ {
   flush()
   cur = ""
   for (i = 1; i <= n; i++) if (tolower($0) ~ ("^[[:space:]]*\\[" sec[i] "\\][[:space:]]*([#;].*)?$")) cur = sec[i]
   if (cur != "" && ++seen[cur] > 1) { bad = 1; exit 2 }
 }
 cur != "" {
   for (i = 1; i <= n; i++) if (sec[i] == cur && tolower($0) ~ ("^[[:space:]]*" key[i] "[[:space:]]*=")) {
     if (++keys[i] > 1) { bad = 1; exit 2 }
     print line[i]; set[i] = 1; replaced = 1
   }
   if (replaced) { replaced = 0; next }
 }
 { print }
 END {
   if (bad) exit 2
   flush()
   for (i = 1; i <= n; i++) if (!set[i]) {
     if (!seen[sec[i]] && !header[sec[i]]) { print "[" sec[i] "]"; header[sec[i]] = 1 }
     print line[i]; set[i] = 1
   }
 }' "$input" > "$temp" || {
 echo 'Ambiguous WSL guest declaration in /etc/wsl.conf; preserved original' >&2; exit 2;
}
changed=false
if ! cmp -s "$temp" "$config"; then
 mv -- "$temp" "$config"
 changed=true
fi
restart=false
if test "$changed" = true || test "$(cat /proc/1/comm)" != systemd; then restart=true; fi
printf '{"changed":%s,"restart":%s}\n' "$changed" "$restart"
"""


def admit_wsl_guest(host, transport) -> dict:
    """Admit the real root UUID namespace, never fabricate a device alias."""
    return json.loads(
        transport.shell_command(
            r"""set -eu
test "$(cat /proc/1/comm)" = systemd || { echo 'molt-gate requires systemd as PID 1; run trunk_loop.py provision --host molt-gate' >&2; exit 2; }
udevadm settle --timeout=30
root_device=$(findmnt -nro SOURCE /)
uuid=$(findmnt -nro UUID /)
mapping=/dev/disk/by-uuid/$uuid
if test -z "$uuid" || ! test -b "$mapping" || ! test "$mapping" -ef "$root_device"; then
 echo "Missing root filesystem UUID mapping: /dev/disk/by-uuid/$uuid for $root_device" >&2; exit 2
fi
printf '{"systemd":true,"root_uuid":"%s"}\n' "$uuid"
"""
        )
    )


def require_lima_backing_room(host: cross_run.Host) -> None:
    """Refuse a Lima host unless this machine's disk can hold one more build.

    The guest's disk is a sparse image on this machine's disk, so the guest's
    own df counts room that may not exist: on 2026-12-08 the guest showed 54
    GB free while the Mac volume under the image had 19 GiB. Guest writes
    allocate image blocks here; guest frees return through discard (fstrim).
    The worker still checks the guest's own volumes at provision. The guest's
    growth is its Cargo targets, so the image admits as that class: the build
    floor plus one proof build.
    """
    from molt.disk_capacity import require_storage_capacity

    require_storage_capacity(
        (host.lima_dir,),
        kind="cargo-target",
        additional_bytes=host.proof_build_gb * 1024**3,
    )


def require_wsl_headroom(host: cross_run.Host, used: int) -> int:
    """df's used blocks include the host-owned Cargo/uv caches on this root
    filesystem. Reserve a whole proof build before shrinking, installing or
    running."""
    if used + host.proof_build_gb * 1024**3 > host.wsl_disk_gb * 1024**3:
        raise ValueError(
            f"{host.name}: {used} used bytes plus {host.proof_build_gb} GiB proof headroom "
            f"exceeds {host.wsl_disk_gb} GiB disk budget"
        )
    return used


# The guest facts a WSL admission depends on, read in one round trip: the
# distro instance (kernel boot id and PID 1's start; a .wslconfig change, a
# VHDX resize and a restart for /etc/wsl.conf all start a new one), the root
# block device's size, and the change times of /etc/wsl.conf and dpkg's
# status (any package install or removal). The last line is the stored key.
WSL_ADMISSION_FILE = "wsl-admission.key"


def _wsl_admission_facts_script(host: cross_run.Host) -> str:
    stored = shlex.quote(str(PurePosixPath(host.remote_dir) / WSL_ADMISSION_FILE))
    return f"""set -eu
printf '%s/%s\n' "$(cat /proc/sys/kernel/random/boot_id)" "$(sed -n 's/.*) //p' /proc/1/stat | cut -d' ' -f20)"
lsblk -bdno SIZE "$(findmnt -nro SOURCE /)"
echo $(stat -c '%n %Y' /etc/wsl.conf /var/lib/dpkg/status 2>/dev/null || true)
df -Pk / | tail -1 | awk '{{print $3}}'
cat {stored} 2>/dev/null || true
"""


def admit_wsl_host(host: cross_run.Host, transport: cross_run.SSHTransport) -> None:
    """Admit the profile and guest once per instance and guest state; check
    disk headroom on every run.

    A run whose facts match the stored key skips the Windows profile read and
    the systemd/udev check (20.7 s of a measured 56 s start, 2026-12-07). The
    key also covers this inventory row, so an inventory edit re-admits.
    """
    instance, size, stamps, used, *stored = transport.shell_command(
        _wsl_admission_facts_script(host)
    ).splitlines()
    require_wsl_headroom(host, int(used) * 1024)
    row = json.dumps(asdict(host), sort_keys=True, default=str)
    key = hashlib.sha256(
        "\0".join((instance, size, stamps, row)).encode("utf-8")
    ).hexdigest()
    if stored == [key]:
        return
    admit_wsl_profile(host, transport)
    admit_wsl_guest(host, transport)
    path = shlex.quote(str(PurePosixPath(host.remote_dir) / WSL_ADMISSION_FILE))
    transport.shell_command(
        f"set -eu\nmkdir -p {shlex.quote(host.remote_dir)}\n"
        f"printf '%s\\n' {key} > {path}.partial\nmv -- {path}.partial {path}"
    )


def worker_slots_idle_script(remote_dir: str) -> str:
    """A shell command that fails while any worker slot holds its lock.

    Every slot (`_acquire_worker_slot`) has its own lock file; a check of the
    first one alone let maintenance stop the distro under a run in another
    slot. A missing lock file is an idle slot.
    """
    stage = shlex.quote(remote_dir)
    return (
        f"( for lock in {stage}/trunk-worker.lock {stage}/trunk-worker.*.lock; do "
        'if test -f "$lock"; then flock -n "$lock" true || exit 1; fi; done )'
    )


def provision_wsl_guest(host, transport) -> dict:
    # As for disk maintenance, never restart an active farm proof.
    transport.shell_command(worker_slots_idle_script(host.remote_dir))
    # The owner approves package installation per host (its inventory record);
    # elsewhere system packages stay an operator step.
    installed = (
        json.loads(transport.wsl_root_command(wsl_packages_script(), timeout=1800))[
            "installed"
        ].split()
        if host.install_system_packages
        else []
    )
    state = json.loads(transport.wsl_root_command(wsl_guest_configuration_script()))
    if state["restart"]:
        transport.windows_command(
            f"& wsl.exe --terminate {ps(host.wsl_distribution)}\n"
            "if ($LASTEXITCODE) { exit $LASTEXITCODE }"
        )
    return {
        **admit_wsl_guest(host, transport),
        "packages_installed": installed,
        "config_changed": state["changed"],
        "restarted": state["restart"],
    }


def provision_host(args, *, transport=None) -> dict:
    cross = authorities()
    host = next(
        (h for h in cross.parse_inventory(args.inventory) if h.name == args.host), None
    )
    if host is None or host.transport != "ssh" or not host.checkout:
        raise ValueError("provision requires an inventoried SSH proof host")
    host_paths(host, "provision")
    transport = transport or cross.SSHTransport(host)
    # Report capacity BEFORE downloading a toolchain or cloning the repository.
    if host.lima_vm is not None:
        require_lima_backing_room(host)
    if host.is_windows:
        disk = "$d=Get-PSDrive C; [pscustomobject]@{free=$d.Free} | ConvertTo-Json -Compress"
        free = json.loads(transport.shell_command(disk))["free"]
    else:
        # ext4's virtual size is not Windows' available NVMe space.
        path = "/mnt/c" if host.wsl_distribution else host.custody_root
        # An uncreated checkout/custody root still belongs to its existing
        # ancestor's filesystem, which may differ from /.
        probe = (
            f"df -Pk {shlex.quote(path)}"
            if host.wsl_distribution
            else f'p={shlex.quote(path)}; while ! test -e "$p"; do p=$(dirname "$p"); done; df -Pk "$p"'
        )
        free = (
            int(transport.shell_command(probe + " | tail -1 | awk '{print $4}'")) * 1024
        )
    if free < host.proof_build_gb * 1024**3:
        raise ValueError(
            f"{host.name}: {free} bytes free; needs {host.proof_build_gb} GiB proof headroom"
        )
    profile = (
        admit_wsl_profile(host, transport, provision_disk=True)
        if host.wsl_distribution
        else None
    )
    guest = provision_wsl_guest(host, transport) if host.wsl_distribution else None
    repository = checked(["git", "-C", str(_REPO_ROOT), "remote", "get-url", "origin"])
    # The host fetches from origin, so the commit must be published there.
    commit = checked(
        [
            "git",
            "-C",
            str(_REPO_ROOT),
            "rev-parse",
            "--verify",
            args.commit + "^{commit}",
        ]
    )
    if not checked(
        [
            "git",
            "-C",
            str(_REPO_ROOT),
            "for-each-ref",
            "--contains",
            commit,
            "--format=%(refname)",
            "refs/remotes/origin",
        ]
    ):
        raise ValueError(
            f"{commit} is on no origin branch, and {host.name} fetches from origin; "
            "push it (or fetch origin) before provisioning"
        )
    uv = host_uv(host)
    result = transport.shell_command(
        provision_script(host, repository=repository, commit=commit),
        timeout=1800,
    )
    retention = json.loads(
        transport.shell_command(
            remote_argv(
                host,
                checkout_python(uv, "-c", RETENTION_STATUS),
                cwd=host.checkout,
            )
        )
    )
    record = {
        "host": host.name,
        "commit": commit,
        "uv": uv,
        "free_bytes": free,
        "proof_build_gb": host.proof_build_gb,
        "wsl": profile,
        "guest": guest,
        "install_log": result,
        "retention": retention,
    }
    print(json.dumps(record), flush=True)
    return record


# Inspect only the existing maintenance owner's bounded epoch directory. No
# sweep is launched merely to report its status; absence is explicitly unknown.
RETENTION_STATUS = r"""
import json
from molt.default_paths import _default_molt_cache
root=_default_molt_cache()
epochs=root/'logs'/'cache_retention'/'automatic'
latest=max(epochs.iterdir(),key=lambda p:p.stat().st_mtime,default=None) if epochs.is_dir() else None
rc=latest/'rc' if latest is not None else None
print(json.dumps({'cache':str(root),'epoch':str(latest) if latest else None,
'returncode':int(rc.read_text().strip()) if rc is not None and rc.is_file() else None}))
"""


def posix_path_head(host) -> str:
    """Every farm shell's PATH: the pinned uv, then rustup's Cargo; never the
    user's ``~/.local/bin``, where another project's uv lives."""
    uv_dir = shlex.quote(str(PurePosixPath(host_uv(host)).parent))
    return f'export PATH={uv_dir}:"$HOME/.cargo/bin:$PATH"'


def remote_argv(host, argv: list[str], *, cwd: str | None = None) -> str:
    if host.is_windows:
        uv_dir = str(PureWindowsPath(host_uv(host)).parent)
        prefix = (
            "$ErrorActionPreference='Stop'; "
            f"$env:PATH={ps(uv_dir + ';')}"
            ' + "$env:USERPROFILE\\.cargo\\bin;$env:PATH"; '
        )
        if cwd:
            prefix += f"Set-Location -LiteralPath {ps(cwd)}; "
        return (
            prefix
            + "& "
            + " ".join(ps(a) for a in argv)
            + "; if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }"
        )
    prefix = posix_path_head(host) + "; "
    if cwd is not None:
        prefix += f"cd {shlex.quote(cwd)} && "
    return prefix + shlex.join(argv)


@dataclass(frozen=True)
class ProcessProbe:
    """One observation of the process at a pid, as the remote OS stores it.

    ``started`` is the start stamp the kernel recorded at process creation; it
    is never recomputed from the wall clock, so it cannot drift. On Linux,
    ``instance`` names the PID namespace's instance: the kernel boot id and
    PID 1's start ticks. A restarted WSL distro is a new init under the same VM
    kernel, so its instance differs. ``instance_started_at`` is diagnostic only.
    """

    pid: int
    state: str
    started: str
    instance: str
    instance_started_at: str

    @classmethod
    def parse(cls, raw: str) -> ProcessProbe:
        data = json.loads(raw)
        names = {field.name for field in fields(cls)}
        if (
            not isinstance(data, dict)
            or set(data) != names
            or type(data["pid"]) is not int
            or data["pid"] <= 0
            or any(not isinstance(data[name], str) for name in names - {"pid"})
        ):
            raise ValueError(f"malformed worker identity probe: {raw!r}")
        return cls(
            **{k: v.strip() if isinstance(v, str) else v for k, v in data.items()}
        )

    @property
    def identity(self) -> tuple[int, str, str] | None:
        """A live process's identity; an absent, zombie or dead pid has none."""
        if not self.state or self.state[0] in "ZX":
            return None
        return (self.pid, self.started, self.instance)


def posix_probe(host) -> str:
    """Define ``molt_probe PID``, which prints one ProcessProbe JSON line.

    Every printed value is digits, hex, a state letter or a timestamp, so
    printf needs no JSON escaping. A missing pid prints empty state and start.
    """
    if host.os == authorities().HostOS.MACOS:
        # kern.boottime moves with sleep and clock steps: diagnostic only.
        return r"""molt_probe() {
 state=$(ps -o stat= -p "$1" 2>/dev/null || true)
 started=$(LC_ALL=C TZ=UTC ps -o lstart= -p "$1" 2>/dev/null || true)
 boot=$(sysctl -n kern.boottime | sed 's/^{ sec = \([0-9]*\),.*/\1/')
 printf '{"pid":%s,"state":"%s","started":"%s","instance":"","instance_started_at":"%s"}\n' "$1" "$(echo $state)" "$(echo $started)" "$(date -u -r "$boot" +%Y-%m-%dT%H:%M:%SZ)"
}
"""
    # proc(5): the fields after the last ") " start with state; starttime is
    # the 20th of them, in clock ticks since the kernel booted.
    return r"""molt_probe() {
 fields=$(sed -n 's/.*) //p' "/proc/$1/stat" 2>/dev/null || true)
 init=$(sed -n 's/.*) //p' /proc/1/stat | cut -d' ' -f20)
 btime=$(awk '$1 == "btime" {print $2}' /proc/stat)
 printf '{"pid":%s,"state":"%s","started":"%s","instance":"%s/%s","instance_started_at":"%s"}\n' "$1" "${fields%% *}" "$(printf '%s\n' "$fields" | cut -d' ' -f20)" "$(cat /proc/sys/kernel/random/boot_id)" "$init" "$(date -u -d "@$((btime + init / $(getconf CLK_TCK)))" +%Y-%m-%dT%H:%M:%SZ)"
}
"""


def windows_probe(pid: str) -> str:
    """Print one ProcessProbe JSON line for a PowerShell pid expression."""
    return (
        f"$probePid=[int]({pid}); "
        '$probe=Get-CimInstance Win32_Process -Filter "ProcessId=$probePid"; '
        # LastBootUpTime is derived from the clock: diagnostic only.
        "$boot=(Get-CimInstance Win32_OperatingSystem).LastBootUpTime.ToUniversalTime(); "
        "[pscustomobject]@{pid=$probePid;"
        "state=$(if ($probe) {'R'} else {''});"
        "started=$(if ($probe) {$probe.CreationDate.ToUniversalTime().ToString('o')} else {''});"
        "instance='';"
        "instance_started_at=$boot.ToString(\"yyyy-MM-dd'T'HH:mm:ss'Z'\")} "
        "| ConvertTo-Json -Compress"
    )


# CIM passes this command line to wsl.exe, whose --exec mode splits it with
# CommandLineToArgvW and runs no shell. Admit only words that need no quoting.
_WSL_WORD = re.compile(r"[A-Za-z0-9_./-]+")


def wsl_launch_script(host, argv: list[str], directory: str, stage: str) -> str:
    """The script wsl.exe runs: publish identity, then become the worker.

    ``exec`` keeps the pid and start stamp, so the published identity is the
    worker's own. Its exit ends the wsl.exe client that holds the instance.
    """
    stage_path = PurePosixPath(stage)
    identity = shlex.quote(str(stage_path / "worker.identity"))
    return f"""set -eu
exec </dev/null >>{shlex.quote(str(stage_path / "worker.log"))} 2>&1
{posix_probe(host)}molt_probe $$ > {identity}.partial
mv -- {identity}.partial {identity}
{posix_path_head(host)}
cd {shlex.quote(directory)}
exec {shlex.join(argv)}
"""


def detached_script(host, argv: list[str], directory: str, stage: str) -> str:
    """Print the launcher acknowledgement, then the worker's ProcessProbe.

    The worker's terminal data, never the launcher, proves completion. Windows
    API contract: Create returns 0 and an out ProcessId. See Microsoft's
    Win32_Process.Create documentation; CIM avoids the OpenSSH session job.
    """
    cross = authorities()
    created = (
        "if ($result.ReturnValue -ne 0 -or $result.ProcessId -le 0) "
        '{ throw "CIM creation refused: $($result.ReturnValue)" }; '
        "$result | Select-Object ReturnValue,ProcessId | ConvertTo-Json -Compress; "
    )
    if host.launcher == cross.DetachedLauncher.WINDOWS_CIM:
        return (
            "$ErrorActionPreference='Stop'; "
            "$result=Invoke-CimMethod -ClassName Win32_Process -MethodName Create "
            "-Arguments @{CommandLine="
            + ps(subprocess.list2cmdline(argv))
            + ";CurrentDirectory="
            + ps(directory)
            + "}; "
            + created
            + windows_probe("$result.ProcessId")
        )
    if host.launcher == cross.DetachedLauncher.WSL_SESSION:
        launch = str(PurePosixPath(stage) / "launch.sh")
        identity = str(PurePosixPath(stage) / "worker.identity")
        if not all(
            _WSL_WORD.fullmatch(word)
            for word in (host.wsl_distribution or "", launch, identity)
        ):
            raise ValueError(f"{host.name}: WSL launch words must need no quoting")
        wsl = f"& wsl.exe -d {host.wsl_distribution} --exec"
        # Observe the client before the identity file: once the client is gone,
        # an identity still absent can never appear.
        return (
            "$ErrorActionPreference='Stop'; "
            "$result=Invoke-CimMethod -ClassName Win32_Process -MethodName Create "
            "-Arguments @{CommandLine="
            + ps(f"wsl.exe -d {host.wsl_distribution} --exec /bin/sh {launch}")
            + "}; "
            + created
            + "do { $alive=[bool](Get-Process -Id $result.ProcessId -ErrorAction SilentlyContinue); "
            f"{wsl} test -s {identity}; "
            f"if ($LASTEXITCODE -eq 0) {{ {wsl} cat {identity}; exit $LASTEXITCODE }}; "
            "Start-Sleep -Milliseconds 250 } while ($alive)"
        )
    if host.launcher == cross.DetachedLauncher.POSIX_SESSION:
        code = (
            "import subprocess,sys; "
            "p=subprocess.Popen(sys.argv[2:],cwd=sys.argv[1],start_new_session=True,"
            "stdin=subprocess.DEVNULL,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL); "
            "print(p.pid)"
        )
        launch = remote_argv(
            host, uv_python(host_uv(host), "-c", code, directory, *argv), cwd=directory
        )
        return (
            f"set -eu\n{posix_probe(host)}pid=$({launch})\n"
            'printf \'{"ReturnValue":0,"ProcessId":%s}\\n\' "$pid"\n'
            'molt_probe "$pid"\n'
        )
    raise ValueError(f"{host.name}: no admitted detached launcher")


def acknowledge(raw: str) -> tuple[int, ProcessProbe | None]:
    """The launcher's process id and the worker's launch-time identity.

    No identity means the worker exited before publishing one.
    """
    first, _, rest = raw.strip().partition("\n")
    result = json.loads(first)
    if (
        not isinstance(result, dict)
        or result.get("ReturnValue") != 0
        or type(result.get("ProcessId")) is not int
        or result["ProcessId"] <= 0
    ):
        raise ValueError("detached launcher did not acknowledge a process")
    return result["ProcessId"], ProcessProbe.parse(rest) if rest.strip() else None


def checked(argv: list[str], *, cwd: Path = _REPO_ROOT, timeout: int = 180) -> str:
    result = authorities()._guarded_run(argv, cwd=cwd, timeout=timeout)
    if result.returncode:
        raise RuntimeError(
            f"{shlex.join(argv)}: exit {result.returncode}\n{result.stderr[-4000:]}\n{result.stdout[-4000:]}"
        )
    return result.stdout.strip()


def exact_commit(revision: str, repo: Path = _REPO_ROOT) -> str:
    # Resolve before crossing a shell or using the value as an evidence path.
    commit = checked(
        ["git", "-C", str(repo), "rev-parse", "--verify", revision + "^{commit}"]
    )
    if not re.fullmatch(r"[0-9a-f]{40}", commit):
        raise ValueError("expected one full Git commit")
    return commit


def host_paths(host, nonce: str) -> tuple[str, str]:
    path_type = PureWindowsPath if host.is_windows else PurePosixPath
    root = path_type(host.custody_root or "")
    checkout = path_type(host.checkout or "")
    stage_parent = path_type(host.remote_dir)
    if (
        not root.is_absolute()
        or checkout != root / "molt-src"
        or not stage_parent.is_relative_to(root)
        or stage_parent == root
    ):
        raise ValueError(
            f"{host.name}: checkout and staging must belong to its custody root"
        )
    if host.is_windows and root.drive.upper() != "C:":
        raise ValueError(
            "Windows source/toolchain custody requires C: per ORCHESTRATION"
        )
    return str(root / "worktrees" / ("trunk-" + nonce)), str(
        root / "worktrees" / ("trunk-controller-" + nonce)
    )


def selected_host(
    inventory: Path | tuple[cross_run.Host, ...],
    name: str,
    cells: list[str],
    *,
    landing: bool = False,
):
    cross = authorities()
    hosts = (
        cross.parse_inventory(inventory) if isinstance(inventory, Path) else inventory
    )
    host = next((h for h in hosts if h.name == name), None)
    if host is None:
        raise ValueError(f"unknown host {name!r}")
    if host.transport != "ssh" or not host.launcher or not host.proof_cells:
        raise ValueError(f"{name}: no admitted SSH proof host configuration")
    if landing:
        if host.os is not cross.HostOS.LINUX or cells != ["landing"]:
            raise ValueError(
                "remote landing gates require an admitted Linux proof host"
            )
    elif (
        not cells or len(set(cells)) != len(cells) or set(cells) - set(host.proof_cells)
    ):
        raise ValueError(f"{name}: select unique commands from {host.proof_cells}")
    host_paths(host, "preflight")
    if host.is_windows:
        if not host.proof_cargo_output_root or not host.proof_metadata_root:
            raise ValueError(
                "Windows proofs require explicit Cargo and metadata fixture roots"
            )
        root = PureWindowsPath(host.custody_root)
        fixture_roots = [
            PureWindowsPath(value)
            for value in (host.proof_cargo_output_root, host.proof_metadata_root)
        ]
        if any(
            not value.is_relative_to(root) or value == root for value in fixture_roots
        ):
            raise ValueError("proof fixture roots must belong to host custody")
        if any(a.is_relative_to(b) for a, b in (fixture_roots, fixture_roots[::-1])):
            raise ValueError("proof fixture roots must be disjoint")
    return host


# Executed with the SUBJECT's interpreter/import path and policy, never imported
# into the controller interpreter. The descriptor is data, not a second selector.
DESCRIBE = r"""
import dataclasses,json,os,pathlib,sys
root=pathlib.Path.cwd()
sys.path[:0]=[str(root),str(root/'src')]
from tools.proof_plan import ProofPlan,_topological_commands
from tools.toolchain_env import selected_toolchains
from molt.dx import DX_ENV_KEYS,canonical_toolchain_root
from molt.tool_releases import discover_tool,tool_release,host_asset
plan=ProofPlan.load()
explicit=sys.argv[1:2]==['--toolchains']
cells=[] if explicit else sys.argv[1:]
commands={c.id:c for cell in cells for c in _topological_commands(plan,command_id=cell)}
names=sys.argv[2:] if explicit else selected_toolchains(plan,commands=cells,family=None,matrix_cell=None,toolchains=[])
policies={p.name:p for p in plan.toolchain_policies}
tools={}
env={key:value for key,value in os.environ.items() if key not in DX_ENV_KEYS}
tool_root=canonical_toolchain_root(root,env,require_exists=False)
def release(name):
    if name in tools:return
    r=tool_release(name,root)
    asset=host_asset(r)
    installed=discover_tool(r,tool_root) if name!='uv' else None
    tools[name]={'asset':dataclasses.asdict(asset),'installed':installed is not None and installed.asset==asset}
    if r.runtime:release(r.runtime)
for name in names:
    p=policies[name]
    if p.projection in {'tool-release','runtime-tool-release'}:release(str(p.data['executable']))
print(json.dumps({'toolchains':names,'releases':tools,'commands':{k:dict(v.data) for k,v in commands.items()}}))
"""


def describe_argv(cells: list[str], toolchains: list[str] | None) -> list[str]:
    """The subject checkout's own description of the selected commands and the
    tool releases they need, printed as one JSON line."""
    return [
        "-c",
        DESCRIBE,
        *(cells if toolchains is None else ["--toolchains", *toolchains]),
    ]


def parse_description(raw: str, cells: list[str], toolchains: list[str] | None) -> dict:
    result = json.loads(raw)
    if toolchains is None and set(cells) - set(result["commands"]):
        raise ValueError("subject policy omitted a selected command")
    return result


class ToolSeed(TypedDict):
    name: str
    asset: dict[str, object]
    file: str | None


def seed_inputs(
    descriptor: dict, transport: cross_run.Transport, local: Path
) -> list[ToolSeed]:
    import shutil

    from molt.dx import canonical_toolchain_root
    from molt.tool_releases import open_pinned_archive, provision_archive

    cache = None
    seeds: list[ToolSeed] = []
    for name, item in descriptor["releases"].items():
        if name == "uv":
            continue  # Official host prerequisite; never ship our own uv binary.
        asset = item["asset"]
        if item["installed"] is True:
            seeds.append({"name": name, "asset": asset, "file": None})
            continue
        if cache is None:
            cache = (
                canonical_toolchain_root(_REPO_ROOT, require_exists=False)
                / "toolchains"
                / "downloads"
                / "sha256"
            )
        leaf = asset["sha256"] + ".archive"
        copy = local / leaf
        if copy.exists():
            seeds.append({"name": name, "asset": asset, "file": leaf})
            continue
        archive = provision_archive(
            url=asset["url"],
            size=asset["size"],
            sha256=asset["sha256"],
            downloads=cache / asset["sha256"] / str(asset["size"]),
        )
        with (
            open_pinned_archive(
                archive, size=asset["size"], sha256=asset["sha256"]
            ) as source,
            copy.open("xb") as dest,
        ):
            shutil.copyfileobj(source.stream, dest)
        transport.push([copy])
        seeds.append({"name": name, "asset": asset, "file": leaf})
    return seeds


def prepare_checkouts(
    host,
    transport,
    bundle: Path | None,
    subject: str,
    controller: str,
    checkout: str,
    control: str,
    *,
    then: str,
) -> str:
    """Add the run's subject and controller worktrees on the host, then run
    the remote command ``then``; returns the last line it prints.

    ``bundle`` carries the commits the host lacks; ``None`` when its checkout
    already contains both (provision checks out the commit it provisions).
    The checkouts and ``then`` take one remote call (about 0.8 s on the
    farm); a shipped bundle adds one push before it.
    """
    imports: list[list[str]] = []
    if bundle is not None:
        transport.push([bundle])
        remote = transport.remote_path(bundle.name)
        imports = [
            ["git", "-C", host.checkout, "bundle", "verify", remote],
            ["git", "-C", host.checkout, "bundle", "unbundle", remote],
        ]
    # These are local object reads/imports, not network Git transfers. SSH/SCP
    # use cross_run's guarded transport; no unattended Git credentials are used.
    adds = [
        ["git", "-C", host.checkout, "worktree", "add", "--detach", path, commit]
        for path, commit in ((checkout, subject), (control, controller))
    ]
    if host.is_windows:
        # PowerShell's argv wrapper already exits on the first command failure.
        script = "\n".join(
            [*(remote_argv(host, argv) for argv in (*imports, *adds)), then]
        )
    else:
        # The two worktrees are independent checkouts: add them together.
        script = "\n".join(
            [
                "set -e",
                *(remote_argv(host, argv) for argv in imports),
                *(
                    f"({remote_argv(host, argv)}) >&2 & a{i}=$!"
                    for i, argv in enumerate(adds)
                ),
                "r=0; wait $a0 || r=$?; wait $a1 || r=$?; test $r -eq 0",
                then,
            ]
        )
    raw = transport.shell_command(script, timeout=180 * (len(imports) + 3))
    lines = raw.splitlines()
    if not lines:
        raise NoDescription(f"subject checkout {checkout} printed no description")
    return lines[-1]


def host_busy(host: "cross_run.Host", transport: "cross_run.Transport") -> bool:
    """Whether a worker holds the host lock: the disk-maintenance probe, read."""
    if host.is_windows:
        script = windows_worker_slots_probe(host.remote_dir)
    else:
        script = (
            worker_slots_idle_script(host.remote_dir) + " && echo idle || echo busy"
        )
    state = transport.shell_command(script)
    if state not in {"idle", "busy"}:
        raise ValueError(f"unexpected worker-slot probe result: {state!r}")
    return state == "busy"


# One read of a POSIX host's work state. A lock's holder is the process with
# the lock file open: the lock helpers close a file they fail to lock. A
# ticket names its waiter's pid. Durations streams log finished tests, so a
# running stage shows each worker's last finished test and its age.
_STATUS_SCRIPT = r"""set -u
R=$1 W=$2 now=$(date +%s) tab=$(printf '\t')
proc() { ps -o etimes= -o args= -p "$1" 2>/dev/null | sed 's/^ *//'; }
for f in "$R"/trunk-worker*.lock "$W"/*.lock; do
  test -e "$f" && printf 'lock\t%s\n' "$f"
done
find /proc -maxdepth 3 -path '/proc/[0-9]*/fd/*' \( -lname "$R/*.lock" -o -lname "$W/*.lock" \) \
  -printf '%h\t%l\n' 2>/dev/null | while IFS=$tab read -r fd target; do
  pid=${fd#/proc/}; pid=${pid%/fd}
  printf 'holder\t%s\t%s\t%s\n' "$target" "$pid" "$(proc "$pid")"
done
for t in "$R"/*.queue/*.ticket "$W"/*.queue/*.ticket; do
  test -e "$t" || continue
  printf 'ticket\t%s\t%s\n' "$t" "$(proc "$(basename "$t" | cut -d- -f3)")"
done
for s in "$R"/*/*/durations-*.jsonl; do
  test -e "$s" && ! test -e "${s%/*/*}/terminal.json" || continue
  printf 'stream\t%s\t%s\t%s\n' "$s" $((now - $(stat -c %Y "$s"))) "$(tail -n 1 "$s")"
done
"""


def host_status(
    inventory: Path, name: str, *, transport: "cross_run.Transport | None" = None
) -> str:
    """Report a farm host's slots, queues and running tests, and how far
    origin/main is past the last green postsubmit; reads, never changes."""
    from molt.custody_layout import SCRATCH_DIRNAME
    from molt.host_capacity import HOST_WORK_DIRNAME
    from tools.molt_dev_queue import LAST_GREEN_REF

    cross = authorities()
    host = next((h for h in cross.parse_inventory(inventory) if h.name == name), None)
    if (
        host is None
        or host.transport != "ssh"
        or host.os is not cross.HostOS.LINUX
        or not host.custody_root
    ):
        raise ValueError(f"status reads /proc: {name!r} is no Linux SSH farm host")
    # The worker resolves host-work through the artifact root, which a farm
    # binds to its custody root (molt.dx.control_state_dir).
    work = PurePosixPath(host.custody_root) / SCRATCH_DIRNAME / HOST_WORK_DIRNAME
    transport = transport or cross.SSHTransport(host)
    output = transport.shell_command(
        "set -- " + shlex.join([host.remote_dir, str(work)]) + "\n" + _STATUS_SCRIPT
    )
    holders: dict[str, list[str]] = {}
    tickets: list[tuple[str, str]] = []
    streams: list[str] = []
    for line in output.splitlines():
        kind, _, rest = line.partition("\t")
        fields_ = rest.split("\t")
        if kind == "lock":
            holders.setdefault(fields_[0], [])
        elif kind == "holder":
            holders.setdefault(fields_[0], []).append(
                f"pid {fields_[1]}: {fields_[2] if len(fields_) > 2 else 'gone'}"
            )
        elif kind == "ticket":
            tickets.append((fields_[0], fields_[1] if len(fields_) > 1 else ""))
        elif kind == "stream":
            # The stream's writer may be mid-line; an unfinished row has no
            # test to report yet.
            try:
                row = json.loads(fields_[2]) if len(fields_) > 2 else {}
            except json.JSONDecodeError:
                row = {}
            streams.append(
                f"{fields_[0].removeprefix(host.remote_dir + '/')}: "
                f"{row.get('nodeid', '-')} {row.get('phase', '')} "
                f"{row.get('outcome', '')}, {fields_[1]} s ago"
            )
    lines = [f"{host.name} (max_workers {host.max_workers})"]
    for lock, held in sorted(holders.items()):
        lines.append(f"  {lock}: " + ("; ".join(sorted(set(held))) or "free"))
    # Ticket names sort by rank, then arrival: the order waiters admit in.
    for ticket, process in sorted(tickets, key=lambda item: Path(item[0]).name):
        lines.append(f"  queued {ticket}: {process or 'dead waiter'}")
    lines += [f"  last finished {stream}" for stream in streams]
    git = ["git", "-C", str(_REPO_ROOT)]
    green = cross._guarded_run(
        [*git, "rev-parse", "--verify", "--quiet", LAST_GREEN_REF], cwd=_REPO_ROOT
    ).stdout.strip()
    if green:
        ahead = checked([*git, "rev-list", "--count", f"{green}..origin/main"])
        lines.append(
            f"  origin/main is {ahead} commit(s) past {LAST_GREEN_REF} {green[:10]}"
        )
    else:
        lines.append(f"  {LAST_GREEN_REF} is absent")
    return "\n".join(lines)


def windows_worker_slots_probe(remote_dir: str) -> str:
    """Probe the same byte zero that the native worker holds with msvcrt."""
    return rf"""
$ErrorActionPreference = 'Stop'
try {{
    $locks = [IO.Directory]::GetFiles({ps(remote_dir)}, 'trunk-worker*.lock')
}} catch [IO.DirectoryNotFoundException] {{
    $locks = @()
}}
foreach ($path in $locks) {{
    if ([IO.Path]::GetFileName($path) -notmatch '^trunk-worker(?:\.\d+)?\.lock$') {{
        continue
    }}
    try {{
        $file = [IO.File]::Open($path, [IO.FileMode]::Open, [IO.FileAccess]::ReadWrite,
            ([IO.FileShare]::ReadWrite -bor [IO.FileShare]::Delete))
    }} catch [IO.FileNotFoundException] {{
        continue
    }}
    try {{
        try {{
            $file.Lock(0, 1)
        }} catch [IO.IOException] {{
            if (($_.Exception.GetBaseException().HResult -band 0xffff) -ne 33) {{ throw }}
            Write-Output 'busy'
            exit 0
        }}
        $file.Unlock(0, 1)
    }} finally {{
        $file.Dispose()
    }}
}}
Write-Output 'idle'
"""


def start(args, *, landing: dict | None = None, repo: Path = _REPO_ROOT) -> Path:
    cross = authorities()
    host = selected_host(
        args.inventory, args.host, args.cell, landing=landing is not None
    )
    # The owned retry: earlier terminal runs give back their allocations
    # before this run allocates (failures are recorded, never raised here).
    retire_terminal_runs(host.name, repo=repo)
    subject = exact_commit(args.commit, repo)
    controller = exact_commit("HEAD", repo)
    # The controller must be committed: copying dirty source would make the
    # worker identity fictional. Test the clean named controller, not a tar overlay.
    if checked(
        ["git", "-C", str(repo), "status", "--porcelain", "--untracked-files=no"]
    ):
        raise ValueError("commit controller changes before a farm run")
    checked(
        [
            "git",
            "-C",
            str(repo),
            "merge-base",
            "--is-ancestor",
            subject,
            controller,
        ]
    )
    transport = cross.SSHTransport(host)
    if host.wsl_distribution:
        admit_wsl_host(host, transport)
    if host.lima_vm is not None:
        require_lima_backing_room(host)
    checkout, control = host_paths(host, transport._nonce)
    from molt.dx import artifact_root

    run_id = datetime.now(UTC).strftime("%Y%m%dT%H%M%SZ") + "-" + transport._nonce
    run_root = (
        artifact_root(repo)
        / "evidence"
        / "trunk-loop"
        / subject
        / host.name
        / "runs"
        / run_id
    )
    run_root.mkdir(parents=True, exist_ok=False)
    from molt.disk_capacity import require_build_capacity

    require_build_capacity((run_root,))
    # The starter holds this lease until the launch is recorded; the OS frees
    # it when the starter exits by any path, so the sweep can close a run
    # whose starter died before any launch (`retire_terminal_runs`).
    with collector_lease(run_root / "run.json", lease=STARTER_LEASE):
        record = {
            "schema": SCHEMA,
            "commit": subject,
            "controller_commit": controller,
            "host": asdict(host),
            "nonce": transport._nonce,
            "stage": transport.execution_dir,
            "checkout": checkout,
            "controller": control,
            "cells": args.cell,
            "run_id": run_id,
            "created_at": datetime.now(UTC).isoformat(),
            "state": RunState.PREPARING.value,
        }
        record_path = run_root / "run.json"
        if landing is not None:
            record["landing"] = landing
        write_json(record_path, record)
        print(f"trunk-loop: recovery record {record_path}", flush=True)
        try:
            script = _prepare_launch(
                args, host, transport, record, record_path, run_root, repo, landing
            )
        except BaseException as exc:
            # No worker was launched: the run is over, with its reason.
            transition(
                record,
                RunState.ABANDONED,
                abandoned={
                    "observed_at": datetime.now(UTC).isoformat(),
                    "error": failure_text(exc),
                },
            )
            write_json(record_path, record)
            raise
        # From here a worker may exist, so a dead starter no longer abandons.
        record["launch_attempted_at"] = datetime.now(UTC).isoformat()
        write_json(record_path, record)
        try:
            if host.launcher == cross.DetachedLauncher.WSL_SESSION:
                # A distro that must boot first delays the identity by seconds.
                raw = transport.windows_command(script, timeout=180)
            else:
                raw = transport.shell_command(script)
            pid, worker = acknowledge(raw)
        except BaseException as exc:
            # The launch command may have started a worker; collect can still
            # find its terminal receipt, so the run stays PREPARING.
            record["launch_error"] = failure_text(exc)
            write_json(record_path, record)
            raise
        transition(
            record,
            RunState.LAUNCHED,
            launcher_pid=pid,
            worker=asdict(worker) if worker is not None else None,
            launched_at=datetime.now(UTC).isoformat(),
        )
        write_json(record_path, record)
        print(
            f"trunk-loop: launched {host.name} pid={pid} "
            f"worker={worker.pid if worker is not None else 'exited'}; "
            f"collect --record {record_path}",
            flush=True,
        )
        return record_path


def source_bundle_base(
    repo: Path, host: cross_run.Host, transport: cross_run.SSHTransport, controller: str
) -> str | None:
    from tools.molt_dev_queue import LAST_GREEN_REF

    # Both subject and controller are served by the controller's history.
    # The host can have objects past its checkout HEAD from earlier runs.
    git = ["git", "-C", str(repo)]
    parent = checked([*git, "rev-list", "--parents", "-1", controller]).split()[1:2]
    green = checked(
        [
            *git,
            "for-each-ref",
            "--merged",
            controller,
            "--format=%(refname) %(objectname)",
            LAST_GREEN_REF,
        ]
    ).splitlines()
    qualified = [
        row.removeprefix(LAST_GREEN_REF + " ")
        for row in green
        if row.startswith(LAST_GREEN_REF + " ")
    ]
    candidates = [controller, *parent, *qualified]
    remote = transport.shell_command(
        remote_argv(
            host,
            [
                "git",
                "-C",
                host.checkout,
                "rev-list",
                "--ignore-missing",
                "--no-walk=unsorted",
                "HEAD",
                *candidates,
            ],
        )
    ).splitlines()
    if not remote or not re.fullmatch(r"[0-9a-f]{40}", remote[0]):
        raise ValueError("cannot bind canonical checkout donor")
    if any(revision not in candidates for revision in remote[1:]):
        raise ValueError("host reported an unexpected Git donor")
    if controller in remote:
        return None
    base = next((revision for revision in candidates if revision in remote), remote[0])
    checked([*git, "cat-file", "-e", base + "^{commit}"])
    return base


def _prepare_launch(
    args,
    host,
    transport,
    record: dict,
    record_path: Path,
    run_root: Path,
    repo,
    landing,
) -> str:
    """Everything before the launch command; returns the launch script."""
    from concurrent.futures import ThreadPoolExecutor

    cross = authorities()
    subject, controller = record["commit"], record["controller_commit"]
    checkout, control = record["checkout"], record["controller"]
    # Independent remote calls (the stage, the host's Git donor) run together.
    with ThreadPoolExecutor(max_workers=2) as pool:
        stage = pool.submit(transport.prepare)
        donor = pool.submit(source_bundle_base, repo, host, transport, controller)
        stage.result()
        base = donor.result()
    bundle: Path | None = None
    if base is not None:
        bundle = run_root / "source.bundle"
        checked(
            [
                "git",
                "-C",
                str(repo),
                "bundle",
                "create",
                str(bundle),
                "HEAD",
                "^" + base,
            ],
            timeout=600,
        )
    toolchains = landing["toolchains"] if landing is not None else None
    raw = prepare_checkouts(
        host,
        transport,
        bundle,
        subject,
        controller,
        checkout,
        control,
        then=remote_argv(
            host,
            checkout_python(host_uv(host), *describe_argv(args.cell, toolchains)),
            cwd=checkout,
        ),
    )
    descriptor = parse_description(raw, args.cell, toolchains)
    record["selection"] = descriptor
    record["seeds"] = seed_inputs(descriptor, transport, run_root)
    write_json(record_path, record)
    pushed = [record_path]
    path_type = PureWindowsPath if host.is_windows else PurePosixPath
    argv = checkout_python(
        host_uv(host),
        str(path_type(control) / "tools" / "trunk_loop.py"),
        "_worker",
        "--record",
        transport.remote_path("run.json"),
    )
    script = detached_script(host, argv, control, transport.execution_dir)
    if host.launcher == cross.DetachedLauncher.WSL_SESSION:
        launch = run_root / "launch.sh"
        launch.write_text(
            wsl_launch_script(host, argv, control, transport.execution_dir),
            encoding="utf-8",
            newline="\n",
        )
        pushed.append(launch)
    transport.push(pushed)
    return script


def record_host(record: dict):
    cross = authorities()
    data = dict(record["host"])
    data["os"] = cross.HostOS(data["os"])
    data["launcher"] = cross.DetachedLauncher(data["launcher"])
    data["proof_cells"] = tuple(data["proof_cells"])
    data["gate_purposes"] = tuple(map(cross.FarmPurpose, data["gate_purposes"]))
    return cross.Host(**data)


def transfer_for_record(record: dict):
    cross = authorities()
    if record.get("schema") != SCHEMA or not re.fullmatch(
        r"[0-9a-f]{32}", record.get("nonce", "")
    ):
        raise ValueError("invalid run recovery record")
    host = record_host(record)
    checkout, control = host_paths(host, record["nonce"])
    transport = cross.SSHTransport(host)
    transport._nonce = record["nonce"]
    sep = "\\" if host.is_windows else "/"
    transport.execution_dir = (
        host.remote_dir.rstrip("/\\") + sep + "molt-cross-" + record["nonce"]
    )
    if (
        transport.execution_dir != record["stage"]
        or checkout != record["checkout"]
        or control != record["controller"]
    ):
        raise ValueError("run recovery paths do not match owned allocations")
    return host, transport


class WorkerVanished(RuntimeError):
    """The worker is gone and published no terminal receipt."""


class RunCancelled(RuntimeError):
    """The run's owner cancelled it; no verdict exists."""


class ResultRefused(ValueError):
    """A finished result that will never be admitted.

    The rule: a fault a retry can change (remote output, a fresh pull and
    its digest) is a plain ValueError, and the run stays collectable. A
    fault on bytes already digest-verified, or on retained local state that
    no retry rewrites, is ResultRefused: collecting again fails the same way.
    """


class NoDescription(RuntimeError):
    """The subject checkout printed no description of its commands."""


COLLECTOR_LEASE = "collector.lock"
# Held by `start` from the record's first write until the launch is recorded.
STARTER_LEASE = "starter.lock"


@contextlib.contextmanager
def collector_lease(
    record_path: Path, *, lease: str = COLLECTOR_LEASE
) -> Iterator[None]:
    """Hold one of the run's leases while this process acts on the run.

    The OS releases the lock when the holder exits by any path, SIGKILL
    included, so a free lease proves its holder is gone (`collector_alive`).
    Two holders of one lease refuse each other.
    """
    from molt.file_locks import _release_file_lock, _try_acquire_file_lock

    handle = _try_acquire_file_lock(record_path.parent / lease)
    if handle is None:
        raise RuntimeError(f"another process holds {lease} of {record_path}")
    try:
        yield
    finally:
        _release_file_lock(handle)


def collector_alive(record_path: Path, *, lease: str = COLLECTOR_LEASE) -> bool | None:
    """Whether a live process holds the run's ``lease``; None for a run whose
    holder predates the lease."""
    from molt.file_locks import _release_file_lock, _try_acquire_file_lock

    path = record_path.parent / lease
    if not path.exists():
        return None
    handle = _try_acquire_file_lock(path, create=False)
    if handle is None:
        return True
    _release_file_lock(handle)
    return False


# A cancelled worker gets this long to exit on SIGTERM before SIGKILL.
CANCEL_GRACE_S: Final = 20


def posix_stop_tree_script(host: "cross_run.Host", worker: ProcessProbe) -> str:
    """Stop the worker and every descendant still bearing its recorded start
    stamp; print one JSON summary line.

    Each pid is matched to its snapshot stamp again before every signal, so a
    reused pid is never signalled. A zombie or exited pid no longer counts.
    """
    return (
        posix_probe(host)
        + rf"""live_started() {{
 out=$(molt_probe "$1")
 case $(printf '%s' "$out" | sed -n 's/.*"state":"\([^"]*\)".*/\1/p') in
  ''|Z*|X*) ;;
  *) printf '%s' "$out" | sed -n 's/.*"started":"\([^"]*\)".*/\1/p' | tr ' ' _ ;;
 esac
}}
root={int(worker.pid)}
if [ "$(live_started $root)" != {shlex.quote(worker.started.replace(" ", "_"))} ]; then
 echo '{{"root":"changed","signalled":0,"killed":0}}'
 exit 0
fi
tree=$root
frontier=$root
while [ -n "$frontier" ]; do
 frontier=$(ps -A -o pid= -o ppid= | awk -v f=" $frontier " 'index(f, " " $2 " ") {{print $1}}' | tr '\n' ' ' | sed 's/ *$//')
 if [ -n "$frontier" ]; then tree="$tree $frontier"; fi
done
snap=""
for p in $tree; do s=$(live_started $p); if [ -n "$s" ]; then snap="$snap $p:$s"; fi; done
same() {{ [ "$(live_started "${{1%%:*}}")" = "${{1#*:}}" ]; }}
signalled=0
for e in $snap; do if same $e; then kill -TERM "${{e%%:*}}" 2>/dev/null && signalled=$((signalled + 1)); fi; done
waited=0
while [ $waited -lt {CANCEL_GRACE_S} ]; do
 alive=0
 for e in $snap; do if same $e; then alive=1; break; fi; done
 if [ $alive -eq 0 ]; then break; fi
 sleep 1
 waited=$((waited + 1))
done
killed=0
for e in $snap; do if same $e; then kill -KILL "${{e%%:*}}" 2>/dev/null && killed=$((killed + 1)); fi; done
printf '{{"root":"stopped","signalled":%s,"killed":%s}}
' $signalled $killed
"""
    )


def windows_stop_tree_script(worker: ProcessProbe) -> str:
    """The Windows form of `posix_stop_tree_script`: CIM creation stamps
    identify every process; a child must start after its parent, so a reused
    parent pid adopts no unrelated process. Windows has no SIGTERM for console
    processes, so the tree is stopped at once."""
    pid = int(worker.pid)
    return (
        "$ErrorActionPreference='Stop'; "
        "$all=@(Get-CimInstance Win32_Process | Select-Object ProcessId,ParentProcessId,CreationDate); "
        f"$root=$all | Where-Object {{ $_.ProcessId -eq {pid} }}; "
        "if (-not $root -or $root.CreationDate.ToUniversalTime().ToString('o') -ne "
        + ps(worker.started)
        + ') { \'{"root":"changed","signalled":0,"killed":0}\'; exit 0 }; '
        "$tree=@($root); $frontier=@($root); "
        "while ($frontier.Count) { $next=@(); foreach ($parent in $frontier) { "
        "$next+=@($all | Where-Object { $_.ParentProcessId -eq $parent.ProcessId "
        "-and $_.ProcessId -ne $parent.ProcessId -and $_.CreationDate -ge $parent.CreationDate }) }; "
        "$tree+=$next; $frontier=$next }; "
        "$killed=0; foreach ($p in $tree) { "
        '$now=Get-CimInstance Win32_Process -Filter "ProcessId=$($p.ProcessId)"; '
        "if ($now -and $now.CreationDate -eq $p.CreationDate) { "
        "Stop-Process -Id $p.ProcessId -Force -ErrorAction SilentlyContinue; $killed++ } }; "
        '\'{"root":"stopped","signalled":0,"killed":\' + $killed + \'}\''
    )


def cancel(record_path: Path, *, reason: str) -> RunState:
    """Stop a launched run's worker tree and close the run as CANCELLED.

    A run that published its terminal receipt first is collected instead; the
    answer is the state the record ends in. A refused result (ResultRefused)
    still ends the run as CANCELLED, with the refusal recorded; any other
    collection fault raises and leaves the run LAUNCHED. Only the recorded worker and its
    descendants, each matched to its start stamp, are signalled. Cancelling
    takes the collector lease, so a run with a live collector is refused: stop
    the collector, which cancels its run.
    """
    with collector_lease(record_path):
        return _cancel_leased(record_path, reason=reason)


def _cancel_leased(record_path: Path, *, reason: str) -> RunState:
    record = json.loads(record_path.read_text(encoding="utf-8"))
    state = RunState(record["state"])
    if state is not RunState.LAUNCHED:
        raise InvalidRunTransition(
            f"{record['run_id']}: only a launched run is cancelled ({state})"
        )
    host, transport = transfer_for_record(record)
    launched = (
        ProcessProbe(**record["worker"]) if record.get("worker") is not None else None
    )
    current, terminal = observe(host, transport, launched)
    refused = None
    if terminal is not None:
        try:
            _collect_live(record_path, record)
            return RunState(
                json.loads(record_path.read_text(encoding="utf-8"))["state"]
            )
        except ResultRefused as exc:
            # The caller abandons this run, and its worker is done: a refused
            # result still closes the run, or every later start collects it.
            refused = failure_text(exc)
    stopped = None
    if (
        refused is None
        and launched is not None
        and launched.identity is not None
        and current is not None
        and current.identity == launched.identity
    ):
        script = (
            windows_stop_tree_script(launched)
            if host.is_windows
            else posix_stop_tree_script(host, launched)
        )
        raw = transport.shell_command(script, timeout=CANCEL_GRACE_S + 120)
        stopped = json.loads(raw.strip().splitlines()[-1])
    transition(
        record,
        RunState.CANCELLED,
        cancelled={
            "observed_at": datetime.now(UTC).isoformat(),
            "reason": reason,
            "stopped": stopped,
            "result_refused": refused,
        },
    )
    write_json(record_path, record)
    print(
        f"trunk-loop: cancelled {record['run_id']}: {reason}; {stopped}"
        + (f"; result refused: {refused}" if refused else ""),
        flush=True,
    )
    retire_remote_run(record_path, record)
    return RunState.CANCELLED


@contextlib.contextmanager
def interrupt_on_termination() -> Iterator[None]:
    """Turn SIGTERM and SIGHUP into KeyboardInterrupt while a collector waits,
    so a stopped landing cancels its farm run instead of orphaning it."""
    import signal
    import threading

    if threading.current_thread() is not threading.main_thread():
        yield
        return

    def interrupt(signum: int, frame: FrameType | None) -> NoReturn:
        raise KeyboardInterrupt(f"signal {signum}")

    names = [name for name in ("SIGTERM", "SIGHUP") if hasattr(signal, name)]
    previous = {name: signal.signal(getattr(signal, name), interrupt) for name in names}
    try:
        yield
    finally:
        for name, handler in previous.items():
            signal.signal(getattr(signal, name), handler)


# A waiting collector's round trip holds this long on the remote host, which
# checks for the receipt each second: completion is seen within a second, and
# the wait costs one SSH round trip per REMOTE_WAIT_S. The 20 s host-side poll
# it replaces added up to 20 s to every exec (10 s on average).
REMOTE_WAIT_S = 50
# A waiting collector keeps its run this long without one completed round
# trip, then stops and the landing cancels the run.
UNREACHABLE_LIMIT_S = 600
UNREACHABLE_POLL_S = 10


def observe(
    host: cross_run.Host,
    transport: cross_run.SSHTransport,
    worker: ProcessProbe | None,
    *,
    wait_s: int = 0,
) -> tuple[ProcessProbe | None, dict | None]:
    """One round trip: the worker's process first, then its terminal receipt.

    A receipt still absent after the worker was seen gone can never appear;
    the reverse order would race the worker's last publication. With
    ``wait_s``, the host first waits up to that many seconds while the
    receipt is absent and the worker's pid exists; the probe then decides.
    """
    marker = transport.remote_path("terminal.json")
    pid = int(worker.pid) if worker else None
    if host.is_windows:
        probe = windows_probe(str(pid)) if worker else "'null'"
        wait = (
            f"$waited=0; while (-not (Test-Path -LiteralPath {ps(marker)}) -and "
            f"(Get-Process -Id {pid} -ErrorAction SilentlyContinue) -and "
            f"$waited -lt {int(wait_s)}) {{ Start-Sleep -Seconds 1; $waited++ }}\n"
            if worker and wait_s
            else ""
        )
        script = (
            f"{wait}{probe}\nif (Test-Path -LiteralPath {ps(marker)}) "
            f"{{ Get-Content -Raw -LiteralPath {ps(marker)} }}"
        )
    else:
        probe = f"{posix_probe(host)}molt_probe {pid}" if worker else "echo null"
        wait = (
            f"waited=0; while test ! -f {shlex.quote(marker)} && "
            f"kill -0 {pid} 2>/dev/null && test $waited -lt {int(wait_s)}; "
            "do sleep 1; waited=$((waited + 1)); done\n"
            if worker and wait_s
            else ""
        )
        script = (
            f"set -eu\n{wait}{probe}\n"
            f"if test -f {shlex.quote(marker)}; then cat {shlex.quote(marker)}; fi"
        )
    first, _, rest = transport.shell_command(script, timeout=60 + wait_s).partition(
        "\n"
    )
    current = None if first.strip() == "null" else ProcessProbe.parse(first)
    return current, json.loads(rest) if rest.strip() else None


def worker_vanished(
    record_path: Path,
    record: dict,
    host,
    transport,
    launched: ProcessProbe | None,
    current: ProcessProbe | None,
) -> NoReturn:
    """Record the evidence and fail at once; never wait on a vanished worker."""
    if launched is None or launched.identity is None:
        reason = "it exited before publishing its identity"
    elif current is not None and current.instance != launched.instance:
        scope = "distro" if host.wsl_distribution else "host"
        reason = (
            f"{scope} restarted at {current.instance_started_at} (worker launched "
            f"under the instance started at {launched.instance_started_at})"
        )
    elif current is None or not current.state:
        reason = "the process no longer exists"
    elif current.identity is None:
        reason = f"the process exited (state {current.state})"
    else:
        reason = f"the pid now names another process started {current.started}"
    log = record_path.parent / "worker.log"
    try:
        transport.pull("worker.log", log)
        retained = str(log)
    except (OSError, RuntimeError, ValueError, subprocess.SubprocessError) as exc:
        retained = f"unavailable ({exc})"
    pid = launched.pid if launched is not None else record.get("launcher_pid")
    transition(
        record,
        RunState.VANISHED,
        vanished={
            "observed_at": datetime.now(UTC).isoformat(),
            "reason": reason,
            "current": asdict(current) if current is not None else None,
            "worker_log": retained,
        },
    )
    write_json(record_path, record)
    raise WorkerVanished(
        f"worker {pid} on {host.name} is gone with no terminal receipt: {reason}; "
        f"remote stage {record['stage']} retained; worker log {retained}"
    )


# A cell's results may nest: a landing writes per-gate logs beside its receipt.
# Every run kind shares one
# bound; a member must stay inside a selected cell's directory.
MAX_RESULT_MEMBER_DEPTH = 16
MAX_RESULT_MEMBER_BYTES = 512 * 1024 * 1024


def admitted_result_member(item: zipfile.ZipInfo, cells) -> PurePosixPath:
    """The archive member's path inside its cell, or ValueError."""
    path = PurePosixPath(item.filename)
    if (
        "\\" in item.filename
        or path.is_absolute()
        or ".." in path.parts
        or not (2 <= len(path.parts) <= MAX_RESULT_MEMBER_DEPTH)
        or path.parts[0] not in cells
        or item.file_size > MAX_RESULT_MEMBER_BYTES
    ):
        raise ValueError(f"unexpected result archive member {item.filename}")
    return path


def collect(
    record_path: Path,
    *,
    wait: bool = True,
    inventory: tuple[cross_run.Host, ...] | None = None,
) -> int:
    record = json.loads(record_path.read_text(encoding="utf-8"))
    match RunState(record["state"]):
        case RunState.COLLECTED:
            # Terminal: answer from the record; the remote stage may be gone.
            return _recorded_collection(record_path, record, inventory=inventory)
        case RunState.VANISHED:
            raise WorkerVanished(
                f"{record['run_id']}: recorded vanished at "
                f"{record['vanished']['observed_at']}: {record['vanished']['reason']}"
            )
        case RunState.ABANDONED:
            raise RuntimeError(
                f"{record['run_id']}: start was abandoned before any launch "
                f"({record['abandoned']['error']}); nothing to collect"
            )
        case RunState.CANCELLED:
            raise RunCancelled(
                f"{record['run_id']}: cancelled at "
                f"{record['cancelled']['observed_at']}: {record['cancelled']['reason']}"
            )
        case RunState.PREPARING | RunState.LAUNCHED:
            pass
    if not wait:
        return _collect_live(record_path, record, inventory=inventory)
    with collector_lease(record_path):
        return _collect_live(record_path, record, wait=True, inventory=inventory)


def _collect_live(
    record_path: Path,
    record: dict,
    *,
    wait: bool = False,
    inventory: tuple[cross_run.Host, ...] | None = None,
) -> int:
    host, transport = transfer_for_record(record)
    launched = (
        ProcessProbe(**record["worker"]) if record.get("worker") is not None else None
    )
    blind_since: float | None = None
    while True:
        try:
            current, terminal = observe(
                host, transport, launched, wait_s=REMOTE_WAIT_S if wait else 0
            )
        except (authorities().HostUnreachable, subprocess.TimeoutExpired) as exc:
            # An observation only reads, and the run is detached: a failed
            # round trip says nothing about it (2026-12-08: one dropped SSH
            # read cancelled a landing 18 minutes into its gates).
            blind_since = time.monotonic() if blind_since is None else blind_since
            if not wait or time.monotonic() - blind_since > UNREACHABLE_LIMIT_S:
                raise
            print(
                f"trunk-loop: {record['run_id']} host unreachable "
                f"({failure_text(exc)[:200]}); the run continues there",
                flush=True,
            )
            time.sleep(UNREACHABLE_POLL_S)
            continue
        blind_since = None
        if terminal is not None:
            break
        if "launcher_pid" not in record:
            raise RuntimeError(
                f"{record['run_id']}: launch was never acknowledged, so no worker "
                f"identity exists and no terminal receipt was published; remote "
                f"stage {record['stage']} retained"
            )
        if (
            launched is None
            or launched.identity is None
            or current is None
            or current.identity != launched.identity
        ):
            worker_vanished(record_path, record, host, transport, launched, current)
        if not wait:
            print("trunk-loop: completion unknown; retain stage and collect later")
            return 3
        print(
            f"trunk-loop: {record['run_id']} worker {launched.pid} alive; "
            "waiting for terminal receipt",
            flush=True,
        )
    if (
        terminal.get("commit") != record["commit"]
        or terminal.get("run_id") != record["run_id"]
    ):
        raise ResultRefused("terminal result does not bind this run")
    destination = record_path.parent / "results.zip"
    if destination.exists():
        if digest(destination) != terminal["archive_sha256"]:
            # Retained: nothing re-pulls it while it exists.
            raise ResultRefused(
                "retained result archive differs from terminal identity"
            )
    else:
        partial = record_path.parent / "results.zip.partial"
        transport.pull("results.zip", partial)
        if digest(partial) != terminal["archive_sha256"]:
            raise ValueError(
                "collected result archive digest mismatch; retain partial transfer"
            )
        from molt.file_publication import durable_publish_exclusive

        durable_publish_exclusive(partial, destination)
    if digest(destination) != terminal["archive_sha256"]:
        raise ValueError("collected result archive digest mismatch")
    try:
        status = TerminalStatus(terminal.get("status"))
    except ValueError as exc:
        raise ResultRefused("unknown terminal status") from exc
    if status is not TerminalStatus.INFRASTRUCTURE and (
        {cell["id"] for cell in terminal["cells"]} != set(record["cells"])
        or not all(cell.get("receipt") is True for cell in terminal["cells"])
    ):
        raise ResultRefused("terminal result omits selected proof receipts")
    root = record_path.parents[2]
    try:
        _admit_verified_archive(destination, record, terminal, root)
    except ResultRefused:
        raise
    except (ValueError, KeyError, zipfile.BadZipFile) as exc:
        # The archive passed its digest: a retry reads the same bytes.
        raise ResultRefused(f"verified result archive refused: {exc}") from exc
    transition(record, RunState.COLLECTED, terminal=terminal)
    write_json(record_path, record)
    retire_remote_run(record_path, record, inventory=inventory)
    print(f"trunk-loop: collected {root}; status={status}", flush=True)
    return 0 if status is TerminalStatus.SUCCESS else 1


def _admit_verified_archive(
    destination: Path, record: dict, terminal: dict, root: Path
) -> None:
    """Check each cell's receipt in the digest-verified archive, then extract
    its members under the run's evidence directories."""
    with zipfile.ZipFile(destination) as archive:
        for cell in terminal["cells"]:
            receipt = json.loads(archive.read(cell["id"] + "/receipt.json"))
            # A landing executor that stopped before a clean run never bound
            # its tree (the worker's same rule); its error is the verdict.
            stopped = (
                "landing" in record
                and receipt.get("status") == TerminalStatus.INFRASTRUCTURE
            )
            if receipt.get("source_commit") != record["commit"] or (
                not stopped
                and receipt.get("source_tree_state") != SourceTreeState.CLEAN
            ):
                raise ResultRefused(
                    "collected proof receipt has different or dirty source"
                )
        for item in archive.infolist():
            path = admitted_result_member(item, record["cells"])
            target = root / path.parts[0] / record["run_id"] / Path(*path.parts[1:])
            target.parent.mkdir(parents=True, exist_ok=True)
            content = archive.read(item)
            if target.exists():
                if target.read_bytes() != content:
                    raise ResultRefused(f"retained evidence changed: {target}")
            else:
                from molt.file_publication import atomic_write_bytes

                atomic_write_bytes(target, content, exclusive=True)


def _recorded_collection(
    record_path: Path,
    record: dict,
    *,
    inventory: tuple[cross_run.Host, ...] | None = None,
) -> int:
    """Re-read a collected run from its retained, digest-checked archive."""
    terminal = record["terminal"]
    archive = record_path.parent / "results.zip"
    if not archive.is_file() or digest(archive) != terminal["archive_sha256"]:
        raise ValueError(
            f"{record['run_id']}: collected run lost or changed its retained archive"
        )
    status = TerminalStatus(terminal["status"])
    print(
        f"trunk-loop: {record['run_id']} already collected; status={status}", flush=True
    )
    retire_remote_run(record_path, record, inventory=inventory)
    return 0 if status is TerminalStatus.SUCCESS else 1


class RemoteRetirement(StrEnum):
    """What retirement did with a terminal run's remote allocations.

    Retirement is orthogonal to the run lifecycle: a COLLECTED, VANISHED,
    ABANDONED or CANCELLED run is retired afterwards and never re-enters
    RunState.
    """

    RETIRED = "retired"  # stage, worktrees and proof roots removed
    DEFERRED = "deferred"  # the worker still runs; retried by the next sweep
    FAILED = "failed"  # an allocation refused removal; retried by the next sweep


_TERMINAL_RUN_STATES: Final = frozenset(
    {RunState.COLLECTED, RunState.VANISHED, RunState.ABANDONED, RunState.CANCELLED}
)
_RETIREMENT_TIMEOUT_S: Final = 300.0


def retire_remote_run(
    record_path: Path,
    record: dict,
    *,
    inventory: tuple[cross_run.Host, ...] | None = None,
) -> RemoteRetirement:
    """Remove a terminal run's remote stage, worktrees and proof roots.

    The local record and evidence are complete before this runs; a failure is
    recorded and retried by the next sweep, never raised into a landing.
    Allocation paths must match the owned allocation rule and the request's
    admitted host. A standalone recovery without that snapshot validates its
    destructive retirement against the current local inventory.
    """
    if RunState(record["state"]) not in _TERMINAL_RUN_STATES:
        raise InvalidRunTransition(
            f"{record['run_id']}: only a terminal run retires its allocations"
        )
    previous = record.get("remote_retirement") or {}
    if previous.get("status") == RemoteRetirement.RETIRED:
        return RemoteRetirement.RETIRED
    try:
        status, detail = _retire_allocations(record_path, record, inventory=inventory)
    except Exception as exc:  # noqa: BLE001 - recorded, retried by the next sweep
        status, detail = RemoteRetirement.FAILED, failure_text(exc)
    record["remote_retirement"] = {
        "status": status,
        "observed_at": datetime.now(UTC).isoformat(),
        "detail": detail,
    }
    write_json(record_path, record)
    if status is not RemoteRetirement.RETIRED:
        print(
            f"trunk-loop: {record['run_id']} retirement {status}: {detail}", flush=True
        )
    return status


def _retire_allocations(
    record_path: Path,
    record: dict,
    *,
    inventory: tuple[cross_run.Host, ...] | None,
) -> tuple[RemoteRetirement, str]:
    host, transport = transfer_for_record(record)
    hosts = (
        authorities().parse_inventory(_REPO_ROOT / "tools/cross_hosts.toml")
        if inventory is None
        else inventory
    )
    trusted = next((item for item in hosts if item.name == host.name), None)
    if trusted is None or (
        trusted.custody_root,
        trusted.checkout,
        trusted.remote_dir,
    ) != (host.custody_root, host.checkout, host.remote_dir):
        raise ValueError(
            f"{host.name}: the run record's custody paths differ from the inventory"
        )
    for path in (record["stage"], record["checkout"], record["controller"]):
        parts = (PureWindowsPath if host.is_windows else PurePosixPath)(path).parts
        if ".." in parts:
            raise ValueError(f"run allocation path is not normalized: {path}")
    worker = record.get("worker")
    if worker is not None:
        launched = ProcessProbe(**worker)
        current, _terminal = observe(host, transport, launched)
        if (
            launched.identity is not None
            and current is not None
            and current.identity == launched.identity
        ):
            return RemoteRetirement.DEFERRED, f"worker {launched.pid} still runs"
    log = record_path.parent / "worker.log"
    if not log.exists():
        with contextlib.suppress(
            OSError, RuntimeError, ValueError, subprocess.SubprocessError
        ):
            transport.pull("worker.log", log)
    allocations = [(record["checkout"], record["commit"])]
    if record.get("controller_commit"):
        allocations.append((record["controller"], record["controller_commit"]))
    script = worktree_retirement_script(host, allocations)
    if host.is_windows:
        transport.windows_command(script, timeout=_RETIREMENT_TIMEOUT_S)
    else:
        transport.shell_command(script, timeout=_RETIREMENT_TIMEOUT_S)
    transport.cleanup()
    return RemoteRetirement.RETIRED, "stage and worktrees removed"


def worktree_retirement_script(host, allocations: list[tuple[str, str]]) -> str:
    """Remove each worktree only when git registers that exact path at the run's
    commit; anything else at the path is retained and fails the retirement."""
    if host.is_windows:
        rows = ",".join(f"@({ps(path)},{ps(commit)})" for path, commit in allocations)
        return (
            "$ErrorActionPreference='Stop'\n"
            f"$repo={ps(host.checkout)}\n"
            "$listing=@(git -C $repo worktree list --porcelain)\n"
            "if ($LASTEXITCODE) { exit $LASTEXITCODE }\n"
            f"foreach ($row in @({rows})) {{\n"
            " $path=$row[0]; $head=$row[1]; $found=$false; $tree=$null\n"
            " foreach ($line in $listing) {\n"
            "  if ($line.StartsWith('worktree ')) { $tree=$line.Substring(9).Replace('/','\\') }\n"
            "  elseif ($line.StartsWith('HEAD ') -and $tree -ieq $path -and $line.Substring(5) -ceq $head) { $found=$true }\n"
            " }\n"
            " if ($found) { git -C $repo worktree remove --force $path; if ($LASTEXITCODE) { exit $LASTEXITCODE } }\n"
            ' elseif (Test-Path -LiteralPath $path) { throw "$path is not this run\'s registered worktree at $head; retained" }\n'
            "}\n"
        )
    lines = [
        "set -eu",
        f"repo={shlex.quote(host.checkout)}",
        'listing=$(git -C "$repo" worktree list --porcelain)',
    ]
    for path, commit in allocations:
        lines.append(
            f"path={shlex.quote(path)}; head={shlex.quote(commit)}\n"
            'if printf \'%s\\n\' "$listing" | awk -v p="$path" -v c="$head" '
            '\'$1=="worktree" {w=substr($0, 10)} $1=="HEAD" {if (w==p && $2==c) f=1} END {exit !f}\'; then\n'
            ' git -C "$repo" worktree remove --force "$path"\n'
            'elif [ -e "$path" ] || [ -L "$path" ]; then\n'
            ' echo "$path is not this run\'s registered worktree at $head; retained" >&2; exit 3\n'
            "fi"
        )
    return "\n".join(lines) + "\n"


# A launched run older than this has outlived any collector of it (the
# slot wait plus a cold landing's budget), so the sweep resolves it.
ORPHANED_RUN_AGE = timedelta(hours=12)


def retire_terminal_runs(
    host_name: str, *, repo: Path = _REPO_ROOT, now: datetime | None = None
) -> dict[str, RemoteRetirement]:
    """The owned retry: retire every terminal run of ``host_name`` not yet retired.

    A launched run whose collector lease is free lost its collector, and no
    one will act on its verdict: the sweep cancels it at once, which frees its
    worker slot (2026-11-30: a stopped landing's run held a farm slot for 90
    minutes while nine runs queued). A run whose collector predates the lease
    is judged by age: after ``ORPHANED_RUN_AGE`` the sweep collects it once
    without waiting (2026-11-29: a session restart left 39 run worktrees on
    the farm, which then refused every run for disk). A preparing run whose
    starter lease is free and that never tried a launch lost its starter
    before any worker could exist: the sweep abandons it. Every terminal
    state retires below.
    """
    from molt.dx import artifact_root

    outcomes = {}
    now = now or datetime.now(UTC)
    pattern = f"evidence/trunk-loop/*/{host_name}/runs/*/run.json"
    for record_path in sorted(artifact_root(repo).glob(pattern)):
        record = json.loads(record_path.read_text(encoding="utf-8"))
        if record.get("schema") != SCHEMA:
            continue
        state = record.get("state")
        alive = None
        if state in {RunState.LAUNCHED, RunState.PREPARING}:
            lease = COLLECTOR_LEASE if state == RunState.LAUNCHED else STARTER_LEASE
            try:
                alive = collector_alive(record_path, lease=lease)
            except OSError as exc:
                # A lease that cannot be probed (no flock on the volume) is
                # unknown: leave the run open rather than fail every start.
                print(
                    f"trunk-loop: {record_path}: cannot probe {lease} ({exc}); "
                    "left open",
                    file=sys.stderr,
                )
                continue
        if state == RunState.LAUNCHED:
            aged = now - datetime.fromisoformat(record["created_at"]) > ORPHANED_RUN_AGE
            try:
                if alive is False:
                    cancel(record_path, reason="its collector exited")
                elif alive is None and aged:
                    collect(record_path, wait=False)
            except (WorkerVanished, OSError, RuntimeError, ValueError) as exc:
                print(
                    f"trunk-loop: orphaned {record['run_id']}: {exc}", file=sys.stderr
                )
            record = json.loads(record_path.read_text(encoding="utf-8"))
        elif state == RunState.PREPARING and alive is False:
            # The starter writes the record before the OS frees its lease, so
            # this read is its last word.
            record = json.loads(record_path.read_text(encoding="utf-8"))
            if (
                record["state"] == RunState.PREPARING
                and "launch_attempted_at" not in record
            ):
                # Its starter died before any launch: no worker can exist.
                transition(
                    record,
                    RunState.ABANDONED,
                    abandoned={
                        "observed_at": now.isoformat(),
                        "error": "its starter exited before any launch",
                    },
                )
                write_json(record_path, record)
        try:
            terminal = RunState(record["state"]) in _TERMINAL_RUN_STATES
        except ValueError:
            continue
        retired = (record.get("remote_retirement") or {}).get("status")
        if terminal and retired != RemoteRetirement.RETIRED:
            outcomes[record["run_id"]] = retire_remote_run(record_path, record)
    return outcomes


def slot_cargo_target(custody_root: Path, slot: int) -> Path:
    """The Cargo target of one worker slot on a farm host.

    Cargo names a path package's artifacts by its path relative to the
    workspace root, so two run worktrees at different commits produce the same
    artifact names. Two concurrent workers sharing one target therefore
    overwrite each other's crates between a build and the link that uses it
    (2026-11-29: a run linked another commit's molt-codegen-abi and failed
    with E0432). Each slot keeps its own reusable target, at a coordinate of
    the host's storage record (``artifact_index.indexed_target``): every
    canonical Cargo launch leases it, and the collector can retire it.
    """
    return custody_root / "target" / f"farm-slot-{slot}"


def worker_environment(record: dict, slot: int) -> dict[str, str]:
    from molt.dx import RunContext
    from molt.process_environment import ProcessEnvironment

    # DX owns source/toolchain/artifact addresses. Do not inherit a service's
    # foreign virtualenv or cross-cell pytest arguments into the task.
    from molt.dx import CANONICAL_RUN_ENV_KEYS, DX_ENV_KEYS

    baseline = dict(os.environ)
    for key in {
        *CANONICAL_RUN_ENV_KEYS,
        *DX_ENV_KEYS,
        "VIRTUAL_ENV",
        "UV_PROJECT_ENVIRONMENT",
        "MOLT_VENV",
        "PYTHONPATH",
        "PYTEST_ADDOPTS",
        "TMP",
        "TEMP",
        "TMPDIR",
    }:
        baseline.pop(key, None)
    baseline.update(
        PYTHONDONTWRITEBYTECODE="1", PYTHONUTF8="1", PYTHONIOENCODING="utf-8"
    )
    root = Path(record["host"]["custody_root"])
    # One reusable Cargo workspace domain per worker slot, independent of run
    # worktree; concurrent slots never share a target.
    baseline["CARGO_TARGET_DIR"] = str(slot_cargo_target(root, slot))
    baseline["MOLT_DIFF_CARGO_TARGET_DIR"] = baseline["CARGO_TARGET_DIR"]
    # Each run builds a different commit, so incremental state is rarely
    # reused; it held 2.7 GB of a 47 GB slot target (2026-12-08).
    baseline["CARGO_INCREMENTAL"] = "0"
    baseline["RUSTUP_AUTO_INSTALL"] = "0"
    # The same PATH head as every farm shell (posix_path_head): the pinned uv,
    # because proof commands run `uv` by name, then rustup's Cargo, which a CIM
    # worker's registry PATH may lack (rustup installs with --no-modify-path).
    baseline["PATH"] = os.pathsep.join(
        (
            str(Path(host_uv(record_host(record))).parent),
            str(Path.home() / ".cargo" / "bin"),
            baseline.get("PATH", ""),
        )
    )
    env = dict(
        RunContext(Path(record["checkout"])).dx_env(ProcessEnvironment(baseline))
    )
    # dx_env may project an unselected environment address. The existing
    # publisher must choose its immutable generation before venv_env binds it.
    env.pop("UV_PROJECT_ENVIRONMENT", None)
    return env


def fixture_roots(record: dict, env: dict[str, str]) -> dict:
    """Project CI's explicit native-fixture roles through their existing owner.

    These are physical output declarations, not toolchain pins. Never inherit
    another run's roots or choose a volume by a failed test/path budget.
    """
    from tools.proof_queue_pkg.cargo_output_layout import declare_root
    from molt.file_publication import resolve_owned_path

    declarations = {}
    for field, variable in (
        ("proof_cargo_output_root", "MOLT_PROOF_TEST_CARGO_OUTPUT_ROOT"),
        ("proof_metadata_root", "MOLT_PROOF_TEST_METADATA_ROOT"),
    ):
        env.pop(variable, None)
        selected = record["host"].get(field)
        if selected is None:
            continue
        # Root declarations contain durable identity in v2. A v1 worker keeps
        # its nonce directories in the parent and never sees these records.
        parent = resolve_owned_path(Path(selected)) / "v2"
        parent.mkdir(parents=True, exist_ok=True)
        directory = parent / record["nonce"][:16]
        directory.mkdir(exist_ok=False)
        declaration = declare_root(str(directory))
        write_json(
            directory / "trunk-owner.json",
            {
                "schema": SCHEMA,
                "run_id": record["run_id"],
                "nonce": record["nonce"],
                "role": field,
                "root": declaration,
            },
        )
        declarations[field] = declaration
        env[variable] = str(directory)
    return declarations


def wsl_host_room(
    vhdx: str, *, guest_root: Path = Path("/"), mount_root: Path = Path("/mnt")
) -> Callable[[Path], int]:
    """Free-space measurement that credits the WSL image's own slack.

    The guest's ext4 lives in a dynamic VHDX on the Windows drive (mounted at
    /mnt/c). The image grows only when ext4 needs blocks beyond what it already
    holds; blocks a deleted file freed are reused inside the image. So the room
    a guest build has on the Windows drive is the drive's free space plus the
    image's allocated-but-unused bytes. Counting the drive alone refused every
    run on 2026-11-29 (19.7 GB free on C: while the image held 23 GB of slack).
    """
    from molt.disk_capacity import _default_measure_free_bytes

    windows = PureWindowsPath(vhdx)
    host_mount = mount_root / windows.drive.rstrip(":").lower()
    image = host_mount.joinpath(*windows.parts[1:])

    def measure(path: Path) -> int:
        free = _default_measure_free_bytes(path)
        if path != host_mount:
            return free
        stats = os.statvfs(guest_root)
        used = (stats.f_blocks - stats.f_bfree) * stats.f_frsize
        return free + max(0, image.stat().st_size - used)

    return measure


def require_worker_capacity(record: dict, stage: Path, env: Mapping[str, str]) -> None:
    """The run's build capacity: its stage, checkout and toolchain volumes.

    Admit once after the worker takes its slot and before provisioning. A
    capacity observation before slot acquisition can expire while waiting.

    A shortfall runs the Cargo target collector in APPLY mode while other
    runs build. It cannot retire a target in use: ``artifact_index._retire``
    takes the target's record lock exclusively and without waiting, and
    every canonical Cargo launch holds that lock shared until its process
    exits (``hold_artifact_use``); a raw cargo holds the build lock
    ``_retire`` also takes.
    """
    from molt.disk_capacity import (
        DISK_GUARD_HIGH_WATER_ENV,
        minimum_headroom_bytes,
        require_build_capacity,
    )
    from molt.dx import canonical_toolchain_root

    checkout = Path(record["checkout"])
    paths = [
        stage,
        checkout,
        canonical_toolchain_root(checkout, env, require_exists=False),
    ]
    measure = None
    if record["host"].get("wsl_distribution"):
        proof_build_gb = record["host"]["proof_build_gb"]
        if proof_build_gb * 1024**3 > minimum_headroom_bytes(env):
            env = {**env, DISK_GUARD_HIGH_WATER_ENV: str(proof_build_gb)}
        paths.append(Path("/mnt/c"))
        measure = wsl_host_room(record["host"]["wsl_vhdx"])
    require_build_capacity(tuple(paths), env=env, measure_free_bytes=measure)


def provision(record: dict, stage: Path, slot: int) -> dict[str, str]:
    from molt import checkout_provisioning
    from molt.dx import canonical_toolchain_root
    from molt.tool_releases import (
        discover_tool,
        provision_archive,
        provision_tool,
        tool_release,
        host_asset,
    )
    from tools.venv_exec import venv_env, venv_python

    checkout = Path(record["checkout"])
    env = worker_environment(record, slot)
    roots = fixture_roots(record, env)
    tool_root = canonical_toolchain_root(checkout, env, require_exists=False)
    require_worker_capacity(record, stage, env)
    for seed in record["seeds"]:
        release = tool_release(seed["name"], checkout)
        asset = host_asset(release)
        if asdict(asset) != seed["asset"]:
            raise ValueError("transferred asset does not match the subject's manifest")
        leaf = seed["file"]
        if leaf is None:
            installed = discover_tool(release, tool_root)
            if installed is None or installed.asset != asset:
                raise ValueError(
                    f"resident {release.name} changed before worker admission"
                )
        else:
            if leaf != asset.sha256 + ".archive":
                raise ValueError("tool seed does not name its pinned archive")
            archive = provision_archive(
                url=asset.url,
                size=asset.size,
                sha256=asset.sha256,
                downloads=tool_root / "toolchains" / "downloads",
                source=stage / leaf,
            )
            installed = provision_tool(release, tool_root, downloads=archive.parent)
        if release.runtime is None:
            env["PATH"] = (
                str(installed.executable.parent) + os.pathsep + env.get("PATH", "")
            )
    ensured = checkout_provisioning.ensure(
        "uv-environment", checkout, env, guard_source_root=_REPO_ROOT
    )
    if ensured.environment_root is None:
        raise ValueError("provisioning published no development image")
    python = venv_python(ensured.environment_root)
    env = dict(venv_env(venv=ensured.environment_root, env=env, managed=True))
    env["PYTHONPATH"] = os.pathsep.join((str(checkout), str(checkout / "src")))
    require_pinned_uv(
        env.get("PATH", ""), host_uv(record_host(record)), record["host"]["name"]
    )
    # A proof cell admits the UNION before its first test. A landing request
    # admits each toolchain on its own: the executor runs the gates whose
    # closures this host admits and returns the rest to the caller, which runs
    # them on its own host (an execution platform's capabilities, as Bazel
    # routes actions). The executor keeps its own per-command fingerprints.
    code = (
        "import json,os,pathlib,sys; from tools.proof_plan import ProofPlan,admit_toolchains; "
        "from tools.toolchain_env import selected_toolchains; p=ProofPlan.load(); "
        "land=sys.argv[2]=='landing'; "
        "n=json.loads(sys.argv[1]) if land else selected_toolchains(p,commands=sys.argv[3:],family=None,matrix_cell=None,toolchains=[]); "
        "adm=lambda names: admit_toolchains(p.toolchain_policies,tuple(names),python_executable=pathlib.Path(sys.executable),environ=os.environ,root=pathlib.Path.cwd()); "
        "fp={}; refused={}\n"
        "for t in (n if land else [None]):\n"
        "    try: fp.update(adm([t] if land else n).fingerprints)\n"
        "    except Exception as e:\n"
        "        if not land: raise\n"
        "        refused[t]=f'{type(e).__name__}: {e}'[:2000]\n"
        "print(json.dumps({'toolchains':[t for t in n if t not in refused],'refused':refused,'fingerprints':fp}))"
    )
    result = authorities()._guarded_run(
        [
            str(python),
            "-B",
            "-c",
            code,
            json.dumps(record["selection"]["toolchains"]),
            "landing" if "landing" in record else "proof",
            *record["cells"],
        ],
        cwd=checkout,
        env=env,
        timeout=900,
    )
    (stage / "admission.log").write_text(
        result.stdout + result.stderr, encoding="utf-8"
    )
    if result.returncode:
        raise RuntimeError(
            "selected toolchain admission refused before testing; see admission.log\n"
            + result.stderr[-4000:]
        )
    write_json(
        stage / "provision.json",
        {
            "python": str(python),
            "toolchains": record["selection"]["toolchains"],
            "admission": json.loads(result.stdout),
            "fixture_roots": roots,
        },
    )
    return env


_WINDOWS_STD_HANDLES = ((-10, 0), (-11, 1), (-12, 2))  # STD_INPUT/OUTPUT/ERROR


def bind_standard_streams(
    log_path: Path, *, set_std_handle=None, get_osfhandle=None
) -> None:
    """Give the worker real standard streams: stdin from the null device, output to the log.

    A CIM-created Windows process starts with invalid standard handles. dup2
    rebinds only the C runtime descriptors, so `subprocess` children without
    explicit stdio still duplicate the invalid OS handles and fail with
    WinError 6 (the 2026-11-04 bat00 run lost sys.stderr this way). On Windows
    the OS standard handles are pointed at the same descriptors, which is what
    the POSIX launchers already get from `exec </dev/null >>worker.log 2>&1`.
    """
    null = os.open(os.devnull, os.O_RDONLY)
    os.dup2(null, 0)
    os.close(null)
    with log_path.open("ab", buffering=0) as log:
        os.dup2(log.fileno(), 1)
        os.dup2(log.fileno(), 2)
    if (set_std_handle is None) != (get_osfhandle is None):
        raise TypeError("pass both set_std_handle and get_osfhandle, or neither")
    if os.name == "nt" or set_std_handle is not None:
        if set_std_handle is None:
            import ctypes
            import msvcrt

            kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)

            def set_std_handle(which: int, handle: int) -> None:
                if not kernel32.SetStdHandle(which, handle):
                    raise ctypes.WinError(ctypes.get_last_error())

            get_osfhandle = msvcrt.get_osfhandle
        for which, fd in _WINDOWS_STD_HANDLES:
            set_std_handle(which, get_osfhandle(fd))
    # Python's stream objects were built from the startup handles; rebuild them.
    sys.stdin = open(0, encoding="utf-8", closefd=False)
    sys.stdout = open(
        1, "w", encoding="utf-8", errors="backslashreplace", buffering=1, closefd=False
    )
    sys.stderr = open(
        2, "w", encoding="utf-8", errors="backslashreplace", buffering=1, closefd=False
    )


# A run waits this long for a free worker slot before it reports the host busy.
WORKER_SLOT_WAIT_S = 3 * 3600


class WorkerSlot(NamedTuple):
    """A held worker lock and its slot index, which selects the slot's own
    Cargo target (`slot_cargo_target`)."""

    lock: _FileLockHandle
    index: int


def _acquire_worker_slot(
    stage_root: Path, slots: int, *, rank: int, arrival_ns: int
) -> WorkerSlot:
    """One of the host's ``slots`` worker locks; waits for a free one.

    Each run has its own staged worktree, so runs are independent; the slot
    count bounds the host's concurrent memory (``max_workers`` in
    tools/cross_hosts.toml). A busy host queues the run, as a remote
    execution scheduler queues actions, instead of refusing it. Waiters take
    slots by ``rank`` (``FarmPurpose.slot_rank``), then ``arrival_ns``, the
    run's recorded creation time: when the first poller won, a run waited
    4,807 s while younger runs took slots (2026-12-07). A dead waiter's ticket unlocks and leaves the queue.
    """
    from molt.file_locks import FileLockTimeout, _try_acquire_file_lock
    from molt.host_capacity import _drop_ticket, _first_in_line, _take_ticket

    deadline = time.monotonic() + WORKER_SLOT_WAIT_S
    names = [
        "trunk-worker.lock" if slot == 0 else f"trunk-worker.{slot}.lock"
        for slot in range(max(1, slots))
    ]
    queue = stage_root / "trunk-worker.queue"
    ticket, held = _take_ticket(queue, rank, arrival_ns=arrival_ns)
    try:
        while True:
            if _first_in_line(queue, ticket):
                for index, name in enumerate(names):
                    handle = _try_acquire_file_lock(stage_root / name)
                    if handle is not None:
                        return WorkerSlot(handle, index)
            if time.monotonic() >= deadline:
                raise FileLockTimeout(
                    f"all {len(names)} trunk worker slot(s) on this host stayed "
                    f"busy for {WORKER_SLOT_WAIT_S} s"
                )
            time.sleep(5)
    finally:
        _drop_ticket(ticket, held)


def worker(record_path: Path) -> int:
    stage = record_path.parent
    # Bind standard streams before loading repository authorities. No
    # PowerShell redirection (which writes UTF-16) and no inherited SSH pipe.
    bind_standard_streams(stage / "worker.log")
    authorities()
    record = json.loads(record_path.read_text(encoding="utf-8"))
    transfer_for_record(record)
    status = TerminalStatus.INFRASTRUCTURE
    cells = []
    lock = None
    unresolved_child = False
    # A landing waits for the host's integration slot before it takes a
    # worker slot, so a queued landing holds no slot another run could use.
    integration = contextlib.ExitStack()
    held_work_dir = None
    try:
        if (stage / ".molt-owner").read_text(encoding="utf-8").strip() != record[
            "nonce"
        ]:
            raise ValueError("remote staging ownership changed")
        from molt import host_capacity
        from tools.cross_run import FarmPurpose

        purpose = (
            FarmPurpose(record["landing"]["purpose"])
            if "landing" in record
            else FarmPurpose.EXEC
        )
        if purpose.integration:
            held_work_dir = host_capacity.host_work_dir(
                Path(record["checkout"]), worker_environment(record, 0)
            )
            integration.enter_context(
                host_capacity.host_work_slot(
                    held_work_dir,
                    label=f"farm landing {record['run_id']}",
                    work=host_capacity.HostWorkClass.INTEGRATION,
                    say=lambda line: print(line, flush=True),
                )
            )
        slot = _acquire_worker_slot(
            stage.parent,
            record_host(record).max_workers,
            rank=purpose.slot_rank,
            arrival_ns=int(
                datetime.fromisoformat(record["created_at"]).timestamp() * 1e9
            ),
        )
        lock = slot.lock
        from molt.file_locks import _release_file_lock

        def release_host_lock():
            _release_file_lock(lock)

        # The canonical waiter registers its wait later: on shutdown the
        # child closes before its source use and then this host lease.
        atexit.register(release_host_lock)
        for path, commit in (
            (Path(record["checkout"]), record["commit"]),
            (_REPO_ROOT, record["controller_commit"]),
        ):
            if checked(["git", "-C", str(path), "rev-parse", "HEAD"]) != commit:
                raise ValueError("remote source identity changed")
            if checked(
                [
                    "git",
                    "-C",
                    str(path),
                    "status",
                    "--porcelain",
                    "--untracked-files=no",
                ]
            ):
                raise ValueError("remote source has tracked edits")
        env = provision(record, stage, slot.index)
        if held_work_dir is not None:
            # The executor's own request must see this hold, or it would wait
            # for its own worker forever.
            if host_capacity.host_work_dir(Path(record["checkout"]), env) != (
                held_work_dir
            ):
                raise ValueError("the executor resolves another host-work directory")
            env.update(host_capacity.held_slot_environment())
        from tools.venv_exec import venv_python

        python = str(venv_python(Path(env["UV_PROJECT_ENVIRONMENT"])))
        (stage / "trunk_timings.py").write_text(TIMINGS_PLUGIN, encoding="utf-8")
        env["PYTHONPATH"] += os.pathsep + str(stage)
        status = TerminalStatus.SUCCESS
        for cell in record["cells"]:
            directory = stage / cell
            directory.mkdir(exist_ok=False)
            argv = [
                python,
                "-B",
                str(Path(record["checkout"]) / "tools" / "proof_plan.py"),
                "--run-command",
                cell,
                "--receipt",
                str(directory / "receipt.json"),
            ]
            if "landing" in record:
                argv = [
                    python,
                    "-B",
                    "-m",
                    "tools.trunk_landing",
                    "--record",
                    str(record_path),
                    "--output",
                    str(directory),
                ]
            write_json(
                directory / "cmd.json",
                {"argv": argv, "commit": record["commit"], "cwd": record["checkout"]},
            )
            child = dict(env)
            child["PYTEST_ADDOPTS"] = (
                "--junitxml="
                + shlex.quote(str(directory / "junit.xml"))
                + " --durations=0 -p trunk_timings --trunk-durations="
                + shlex.quote(str(directory))
            )
            from tools.detached_execution import _exec_wait_rc

            with (
                chdir(record["checkout"]),
                (directory / "run.log").open("w", encoding="utf-8", buffering=1) as log,
            ):
                returncode = _exec_wait_rc(argv, child, log)
            (directory / "rc").write_text(str(returncode) + "\n", encoding="ascii")
            receipt = json.loads(
                (directory / "receipt.json").read_text(encoding="utf-8")
            )
            # A landing executor that stopped before a clean run writes an
            # INFRASTRUCTURE receipt whose tree state stays unknown; its
            # error, not a binding failure, is what the caller must see.
            stopped = (
                "landing" in record
                and receipt.get("status") == TerminalStatus.INFRASTRUCTURE
            )
            if (
                receipt.get("source_commit") != record["commit"]
                or (
                    not stopped
                    and receipt.get("source_tree_state") != SourceTreeState.CLEAN
                )
                or (
                    "landing" not in record
                    and cell not in {c.get("id") for c in receipt.get("commands", [])}
                )
            ):
                raise ValueError(
                    "proof receipt does not bind the selected clean source and cell"
                )
            copy_declared_evidence(receipt, Path(record["checkout"]), directory)
            cells.append({"id": cell, "returncode": returncode, "receipt": True})
            if (
                "landing" in record
                and TerminalStatus(receipt.get("status"))
                is TerminalStatus.INFRASTRUCTURE
            ):
                status = TerminalStatus.INFRASTRUCTURE
                break
            if receipt.get("execution", {}).get("global_stop_triggered"):
                status = TerminalStatus.INFRASTRUCTURE
                break
            if returncode:
                status = TerminalStatus.FAILURE
                # Cells are independent selections; preserve this failure and
                # continue the next cell, never a dependent command batch.
    except Exception as exc:
        traceback.print_exc()
        status = TerminalStatus.INFRASTRUCTURE
        unresolved_child = getattr(exc, "owned_process", None) is not None
    except BaseException:
        # Resume control interruption after the canonical waiter's atexit
        # closure; an interrupt cannot authorize a terminal completion.
        unresolved_child = True
        raise
    finally:
        if not unresolved_child:
            publish_worker_result(record, stage, cells, status)
            if lock is not None:
                atexit.unregister(release_host_lock)
                release_host_lock()
            integration.close()
    return 0 if status is TerminalStatus.SUCCESS else 1


def copy_declared_evidence(receipt: dict, checkout: Path, directory: Path) -> None:
    """Carry each command's declared evidence into the cell's stage.

    The run checkout is retired after collection and the archive holds only
    ``stage/<cell>/``. The receipt's evidence snapshot names each path and its
    digests, so the collector can verify the copies.
    """
    import shutil

    from molt.portable_paths import portable_relative_path

    for command in receipt.get("commands", ()):
        for snapshot in command.get("evidence_outputs") or ():
            relative = portable_relative_path(snapshot["path"])
            source = checkout / relative
            target = directory / "evidence" / relative
            if source.is_dir():
                shutil.copytree(source, target, symlinks=True)
            elif source.is_file():
                target.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(source, target)


def publish_worker_result(
    record: dict, stage: Path, cells: list, status: TerminalStatus
) -> None:
    """Publish completion only after the existing detached owner closed."""
    sys.stdout.flush()
    sys.stderr.flush()
    for cell in record["cells"]:
        directory = stage / cell
        directory.mkdir(exist_ok=True)
        for name in ("worker.log", "admission.log", "provision.json"):
            source = stage / name
            if source.exists():
                import shutil

                shutil.copyfile(source, directory / name)
    archive = stage / "results.zip"
    with zipfile.ZipFile(archive, "x", compression=zipfile.ZIP_DEFLATED) as output:
        for cell in record["cells"]:
            for item in sorted((stage / cell).rglob("*")):
                if item.is_file():
                    output.write(
                        item, cell + "/" + item.relative_to(stage / cell).as_posix()
                    )
    write_json(
        stage / "terminal.json",
        {
            "schema": SCHEMA,
            "commit": record["commit"],
            "run_id": record["run_id"],
            "status": status,
            "cells": cells,
            "archive_sha256": digest(archive),
            "finished_at": datetime.now(UTC).isoformat(),
            "largest_process_peak_rss_kb": _largest_child_peak_rss_kb(),
        },
    )


def _largest_child_peak_rss_kb() -> int | None:
    """The peak RSS of the largest process this worker's executor tree ran
    (``getrusage(RUSAGE_CHILDREN)``), a lower bound on the run's tree peak;
    it sizes the host's worker slots. Windows has no rusage: None."""
    try:
        import resource
    except ImportError:
        return None
    peak = resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss
    # Linux reports KiB, macOS bytes.
    return peak // 1024 if sys.platform == "darwin" else peak


# Diagnostic duration stream survives an interrupted pytest session that never
# finalizes JUnit. Each process owns its file; xdist workers never share a writer.
# Failure classification remains exclusively ci_triage's JUnit/guard reader.
TIMINGS_PLUGIN = """import json,os,pathlib
_output=None
def pytest_addoption(parser):
    parser.addoption("--trunk-durations",default=None)
def pytest_configure(config):
    global _output
    value=config.getoption("--trunk-durations")
    runs_tests=hasattr(config,"workerinput") or not getattr(config.option,"numprocesses",0)
    if runs_tests:
        # Configure only this run: a test that launches pytest must not inherit
        # -p trunk_timings without its path, or this run's --junitxml.
        os.environ.pop("PYTEST_ADDOPTS",None)
    if value and runs_tests:
        _output=pathlib.Path(value)/("durations-"+str(os.getpid())+".jsonl")
def pytest_runtest_logreport(report):
    if _output is not None:
        with _output.open("a",encoding="utf-8") as stream:
            stream.write(json.dumps({"nodeid":report.nodeid,"phase":report.when,"duration_seconds":report.duration})+"\\n")
"""


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="action", required=True)
    run = sub.add_parser("run")
    run.add_argument(
        "--inventory", type=Path, default=_REPO_ROOT / "tools" / "cross_hosts.toml"
    )
    run.add_argument("--host", required=True)
    run.add_argument("--commit", required=True)
    run.add_argument("--cell", action="append", required=True)
    run.add_argument("--no-wait", action="store_true")
    run.add_argument(
        "--if-idle",
        action="store_true",
        help="skip, staging nothing, while a worker holds the host lock",
    )
    setup = sub.add_parser("provision")
    setup.add_argument(
        "--inventory", type=Path, default=_REPO_ROOT / "tools/cross_hosts.toml"
    )
    setup.add_argument("--host", required=True)
    setup.add_argument(
        "--commit",
        required=True,
        help="commit (on origin) whose doctor and lock the host provisions",
    )
    get = sub.add_parser("collect")
    get.add_argument("--record", type=Path, required=True)
    get.add_argument("--no-wait", action="store_true")
    retire = sub.add_parser(
        "retire", help="retire every terminal run of a host that is not yet retired"
    )
    retire.add_argument("--host", required=True)
    stop = sub.add_parser(
        "cancel", help="stop a launched run's worker tree and close it as cancelled"
    )
    stop.add_argument("--record", type=Path, required=True)
    stop.add_argument("--reason", required=True)
    show = sub.add_parser("status", help="read a Linux farm host's slots and queues")
    show.add_argument(
        "--inventory", type=Path, default=_REPO_ROOT / "tools/cross_hosts.toml"
    )
    show.add_argument("--host", required=True)
    internal = sub.add_parser("_worker", help=argparse.SUPPRESS)
    internal.add_argument("--record", type=Path, required=True)
    args = parser.parse_args(argv)
    if args.action == "_worker":
        return worker(args.record)
    authorities()
    try:
        if args.action == "provision":
            provision_host(args)
            return 0
        if args.action == "status":
            print(host_status(args.inventory, args.host))
            return 0
        if args.action == "collect":
            return collect(args.record, wait=not args.no_wait)
        if args.action == "cancel":
            state = cancel(args.record, reason=args.reason)
            return 0 if state is RunState.CANCELLED else 1
        if args.action == "retire":
            outcomes = retire_terminal_runs(args.host)
            for run_id, status in outcomes.items():
                print(f"trunk-loop: {run_id} {status}")
            return (
                0
                if all(s is RemoteRetirement.RETIRED for s in outcomes.values())
                else 1
            )
        args.inventory = tuple(authorities().parse_inventory(args.inventory))
        if args.if_idle:
            host = selected_host(args.inventory, args.host, args.cell)
            if host_busy(host, authorities().SSHTransport(host)):
                # A periodic measurement never queues behind or competes with
                # a landing gate: before any retirement or staging, the slot
                # is skipped (docs/design/trunk_loop.md, the instruction driver).
                print(f"trunk-loop: {host.name} busy; nothing staged, not measured")
                return 0
        record = start(args)
        return 0 if args.no_wait else collect(record, inventory=args.inventory)
    except (OSError, ValueError, RuntimeError, subprocess.SubprocessError) as exc:
        print(f"trunk-loop: {exc}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())

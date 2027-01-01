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
import math
import os
from pathlib import Path, PurePosixPath, PureWindowsPath
import re
import shlex
import shutil
from shutil import disk_usage
import stat
import subprocess
import sys
import threading
import time
import traceback
from collections.abc import Callable, Generator, Iterator, Mapping, Sequence
from enum import StrEnum
from types import FrameType, MappingProxyType
from typing import TYPE_CHECKING, Final, Literal, NamedTuple, NoReturn
import zipfile

_REPO_ROOT = Path(__file__).resolve().parents[1]
if str(_REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(_REPO_ROOT))

from tools.import_file import bind_repository_imports  # noqa: E402

bind_repository_imports(__file__)

from tools.command_execution import CommandExecutor  # noqa: E402
from tools.molt_dev_try_run import (  # noqa: E402
    PHASE_RECORD,
    PLACEMENT_WAIT,
    WORKER_SLOT_WAIT_S,
    PhaseObservation,
    PhaseRecord,
    ReportPhase,
    TryArm,
    TryPhase,
    ignore_phase,
)
from tools.proof_receipts import SourceTreeState  # noqa: E402

_COMMANDS = CommandExecutor(prefix="MOLT_CROSS", repo_root=_REPO_ROOT)

if TYPE_CHECKING:
    from molt.disk_capacity import (
        BatchReservation,
        BuildVolume,
        LimaSlotPool,
        DiskCapacityReceipt,
    )
    from molt.file_locks import _FileLockHandle
    from molt.host_capacity import Demand, MemoryEnforcement
    from molt.lease_cgroup import LeaseCgroup, WorkerCgroup
    from tools import cross_run
    from tools.proof_plan import CargoTargetAccess
    from tools.molt_dev_policy import SelectedGate

# v4: the record's host snapshot carries gate_purposes and lima_vm, not
# default_gate. A controller reads only its own schema's records: another
# version's host snapshot does not construct its Host. ``memory_enforcement``
# and ``batch_cpus`` stand beside the snapshot, so a version without them reads
# the record. A record without them is from a controller that knows only the
# guard and half of the CPUs.
SCHEMA = "molt.trunk-run.v4"


@dataclass(frozen=True)
class RunLimit:
    """One stop condition across admission, launch and collection."""

    superseded: Callable[[], bool] | None = None
    # The part of a landing try this run is. Its clock separates the wait for
    # a busy host from the run.
    arm: TryArm | None = None

    def remaining(self, maximum: float) -> float:
        if self.arm is None:
            return maximum
        return min(maximum, self.arm.clock.remaining())

    def stopped(self) -> bool:
        return (self.arm is not None and self.arm.clock.expired()) or (
            self.superseded is not None and self.superseded()
        )

    def report(self, phase: TryPhase, holder: str = "") -> None:
        if self.arm is not None:
            self.arm.report(phase, holder)

    def arrive(self, now: datetime) -> datetime:
        """The run's arrival time: that of its try's first run."""
        place = self.arm.clock.place if self.arm is not None else None
        return now if place is None else place.arrive(now)

    def bound_left(self) -> float | None:
        """The longest the run's try can still last; None for another client."""
        return None if self.arm is None else self.arm.clock.bound_left()

    def run_left(self) -> float | None:
        """The run seconds that the run's try has left; None for another client."""
        return None if self.arm is None else self.arm.clock.run_left()

    def keep_place(
        self, transport: cross_run.SSHTransport, phase: TryPhase, record: dict
    ) -> None:
        """Keep the try's place on the host that reported ``phase``."""
        arm = self.arm
        if arm is not None and (place := arm.clock.place) is not None:
            place.observe(
                arm,
                transport.host.name,
                phase,
                lambda: FarmHold(transport, arm.clock.bound_left(), record),
            )


class FarmHold:
    """One try's hold on a Linux farm host, beside the runs of its arms.

    On a host whose kernel holds each grant, a session there holds the try's
    place: development work enters beside it only if the try's full demand
    still fits. On another host it shares the lock that a live precheck
    service holds: worker admission then refuses all development work. Both
    admit another try. The session ends when its input closes: by ``close``, or
    by the death of the landing's process. It also ends after ``seconds``, the
    try's own bound.
    """

    def __init__(
        self, transport: cross_run.SSHTransport, seconds: float, record: dict
    ) -> None:
        from molt.host_capacity import MemoryEnforcement

        self.host = transport.host.name
        bounded = f"timeout {math.ceil(seconds)} cat >/dev/null"
        if transport.host.memory_enforcement is MemoryEnforcement.CGROUP:
            script = _try_place_script(transport.host, record, bounded)
        else:
            lock = shlex.quote(
                str(PurePosixPath(transport.host.remote_dir, PRECHECK_RUN_LOCK))
            )
            script = f"exec 9>>{lock} && flock -s 9 && exec {bounded}\n"
        self._process = _COMMANDS.start_owned(
            transport.input_shell_argv(),
            stdin=subprocess.PIPE,
            stdout=subprocess.DEVNULL,
            bufsize=0,
        )
        assert self._process.stdin is not None
        # A session that is already gone shows in ``close``.
        with contextlib.suppress(BrokenPipeError):
            self._process.stdin.write(script.encode())

    def close(self) -> None:
        if (ended := self._process.poll()) is not None:
            print(
                f"farm: the try's hold on {self.host} ended early (exit {ended}); "
                "development work could enter between its runs",
                flush=True,
            )
        assert self._process.stdin is not None
        self._process.stdin.close()
        try:
            self._process.wait(timeout=authorities().SSH_CONNECT_TIMEOUT_S)
        except subprocess.TimeoutExpired:
            self._process.kill()
            self._process.wait()


def farm_work_dir(host: cross_run.Host) -> Path:
    """The host-work directory that every worker of ``host`` resolves."""
    from molt.custody_layout import SCRATCH_DIRNAME
    from molt.host_capacity import HOST_WORK_DIRNAME

    if not host.custody_root:
        raise ValueError(f"{host.name}: no farm custody root")
    return Path(host.custody_root) / SCRATCH_DIRNAME / HOST_WORK_DIRNAME


def placed_minimum(record: dict, host: str) -> Demand:
    """The largest one-worker phase that placement projected for a run."""
    from molt.host_capacity import Demand

    placement = record.get("placement") or {}
    facts = placement.get("candidates", {}).get(host, {})
    return Demand(
        1,
        max(1, facts.get("minimum_memory", 0)),
        declared_floor_bytes=facts.get("declared_memory", 0),
    )


def placed_batch(record: dict, host: str) -> Demand:
    """The widest batch that placement projected for a run."""
    from molt.host_capacity import Demand

    placement = record.get("placement") or {}
    widest = placement.get("candidates", {}).get(host, {}).get("widest_batch")
    return Demand(1, 1) if widest is None else Demand.from_record(widest)


def _try_place_script(host: cross_run.Host, record: dict, bounded: str) -> str:
    """``host_capacity.TryPlaceHold`` from a shell, while ``bounded`` runs."""
    from molt.host_capacity import try_place, try_places

    name, claim = try_place(arrival_ns(record), placed_batch(record, host.name))
    places = try_places(farm_work_dir(host))
    directory, joining, place = (
        shlex.quote(path.as_posix())
        for path in (places, places / f"{name}.joining", places / f"{name}.place")
    )
    # One line: the shell reads its script from the input that ends ``cat``.
    return (
        f"mkdir -p {directory} && exec 9>>{joining} && flock -n 9 && "
        f"printf %s {shlex.quote(claim.decode())} >&9 && mv {joining} {place} && "
        f"{bounded}; status=$?; rm -f {joining} {place}; exit $status\n"
    )


class RunState(StrEnum):
    """A remote run's lifecycle in run.json (docs/design/state_machines.md)."""

    PREPARING = "preparing"  # record written; stage and checkouts being prepared
    LAUNCHED = "launched"  # the launcher acknowledged a worker
    COLLECTED = "collected"  # terminal receipt checked and evidence retained
    VANISHED = "vanished"  # the worker is gone and published no receipt
    ABANDONED = "abandoned"  # start failed before any launch was attempted
    CANCELLED = "cancelled"  # its owner stopped it; the worker tree was stopped


CLOSED_WORKER_STATES: Final = frozenset(
    {RunState.COLLECTED, RunState.VANISHED, RunState.CANCELLED}
)
# PREPARING -> COLLECTED: the launch acknowledgement was lost, yet the worker
# ran and published its terminal receipt. Terminal states have no exits.
RUN_TRANSITIONS: Final[Mapping[RunState, frozenset[RunState]]] = MappingProxyType(
    {
        RunState.PREPARING: frozenset(
            {
                RunState.LAUNCHED,
                RunState.ABANDONED,
                RunState.COLLECTED,
                RunState.VANISHED,
            }
        ),
        RunState.LAUNCHED: CLOSED_WORKER_STATES,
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
    # Every gate that ran passed. The receipt names those that did not run.
    UNPROVEN = "unproven"
    INFRASTRUCTURE = "infrastructure"  # the run stopped before a verdict


def run_state(record: Mapping[str, object]) -> RunState:
    state = record["state"]
    return state if isinstance(state, RunState) else RunState(state)


def read_run(path: Path) -> dict:
    """Decode the run state once when admitting the local or remote record."""
    record = json.loads(path.read_bytes())
    if not isinstance(record, dict) or "state" not in record:
        raise ValueError(f"{path}: missing run state")
    record["state"] = run_state(record)
    return record


class InvalidRunTransition(RuntimeError):
    """A run record was asked to take an edge its lifecycle does not have."""


def transition(record: dict, target: RunState, **fields: object) -> None:
    """Move ``record`` to ``target`` with ``fields``, or refuse the edge."""
    current = run_state(record)
    if target not in RUN_TRANSITIONS[current]:
        raise InvalidRunTransition(
            f"{record.get('run_id')}: {current} -> {target} is not a run transition"
        )
    record.update(state=target, **fields)


def failure_text(exc: BaseException) -> str:
    return f"{type(exc).__name__}: {exc}"


def authorities():
    from tools import cross_run

    return cross_run


def write_json(path: Path, payload: object) -> None:
    from molt.exact_json import write_exact

    write_exact(path, payload)


def _release_lima_reservation(path: Path, record: Mapping[str, object]) -> None:
    if (device := record.get("lima_backing_device")) is not None:
        from molt.disk_capacity import BuildVolume

        if not isinstance(device, int) or isinstance(device, bool):
            raise ValueError("Lima backing device must be the reserved device number")
        commit = record["commit"]
        if not isinstance(commit, str):
            raise ValueError("Lima backing reservation requires a commit")
        BuildVolume(device).release_lima(commit, path.parent.name)


def _backing_records(
    backing: BuildVolume, runs: Path, host: str
) -> Iterator[tuple[Path, dict]]:
    for commit, owner in backing.lima_runs():
        path = runs / commit / host / "runs" / owner / "run.json"
        try:
            record = read_run(path)
        except (OSError, ValueError):
            continue
        if not (
            isinstance(record, dict)
            and record.get("schema") == SCHEMA
            and record.get("run_id") == owner
            and record.get("nonce") == owner.partition("-")[2]
            and record.get("commit") == commit
            and isinstance(record.get("host"), dict)
            and record["host"].get("name") == host
            and record.get("lima_backing_device") == backing.device
        ):
            continue
        yield path, record


def lima_slot_pool(
    backing: BuildVolume, runs: Path, host: cross_run.Host, demand: FarmDemand
) -> LimaSlotPool:
    from molt.disk_capacity import LimaSlotPool

    numbered = set()
    for _, record in _backing_records(backing, runs, host.name):
        profile = record["host"]
        if (
            profile.get("lima_vm") != host.lima_vm
            or profile.get("remote_dir") != host.remote_dir
            or profile.get("max_workers") != host.max_workers
        ):
            continue
        cells = record.get("cells")
        landing = record.get("landing")
        if not isinstance(cells, list) or not cells:
            continue
        if cells == ["landing"] and (
            not isinstance(landing, dict) or not landing.get("gates")
        ):
            continue
        try:
            held = FarmDemand.selected(cells, landing)
        except (KeyError, TypeError, ValueError, RuntimeError):
            continue  # Keep an unrecognised reservation independent.
        if held.shared:
            numbered.add((record["commit"], record["run_id"]))
    return LimaSlotPool(host.max_workers, frozenset(numbered), demand.shared)


def _release_terminal_holds(backing: BuildVolume, runs: Path, host: str) -> None:
    """Release each reservation whose run has ended, from its run record.

    Run states have no exits from closure. The same durable publication that
    permits normal release is enough even if a later retirement is pending.
    A launched run whose collector is gone is polled once: a vanished worker
    becomes terminal and releases; a live worker keeps its hold. Five holds
    outlived their collectors as `launched`, one for 2 h (2026-12-13).
    """
    for path, record in _backing_records(backing, runs, host):
        owner = record["run_id"]
        if (
            record["state"] is RunState.LAUNCHED
            and lease_state(path) is LeaseState.RELEASED
        ):
            try:
                collect(path, wait=False)
            except (WorkerVanished, OSError, RuntimeError, ValueError) as exc:
                print(f"trunk-loop: hold {owner}: {exc}", file=sys.stderr)
            record = read_run(path)
        if record["state"] in _TERMINAL_RUN_STATES:
            _release_lima_reservation(path, record)


# One marker per run whose host allocations are not yet retired, under
# <artifact root>/evidence/trunk-loop/open-runs/<host>/<run id>. A run's
# creation writes it and its retirement deletes it, so explicit recovery reads only
# open runs: the record glob cost 0.95 s over 1,748 molt-linux records
# (2026-12-14) and Linux starts skipped it, so collected exec runs whose
# collector died kept 13 GB of stages there.
OPEN_RUNS: Final = "open-runs"


def _open_run_marker(record_path: Path) -> Path:
    # record: <trunk-loop>/<controller>/<host>/runs/<run id>/run.json
    trunk, host = record_path.parents[4], record_path.parents[2].name
    return trunk / OPEN_RUNS / host / record_path.parent.name


def _write_run_record(path: Path, record: dict) -> None:
    write_json(path, record)
    if not RUN_TRANSITIONS[record["state"]]:
        _release_lima_reservation(path, record)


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
    # Resolve after checkout and sync. The controller may pin a different
    # release, and a tier-1-only selection misses worker-requested oracles.
    oracle_pins = (
        "from molt.target_python_policy import SUPPORTED_TARGET_PYTHON_SHORT_VERSIONS as versions; "
        "from molt.python_interpreter import parse_target_python_version, target_release_request; "
        "pins = [target_release_request(parse_target_python_version(v)).selector for v in versions]; "
        "print(*pins, sep=chr(10))"
    )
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
$pins = @(& $uv run --locked python -B -c {ps(oracle_pins)})
if ($LASTEXITCODE) {{ exit $LASTEXITCODE }}
& $uv python install --no-bin @pins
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
pins=$("$uv" run --locked python -B -c {shlex.quote(oracle_pins)})
"$uv" python install --no-bin $pins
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


def admit_wsl_profile(
    host: cross_run.Host,
    transport: cross_run.SSHTransport,
    *,
    provision_disk: bool = False,
    growth_bytes: int | None = None,
) -> dict:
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
    profile["used_bytes"] = require_wsl_headroom(host, used, growth_bytes)
    if profile["disk_bytes"] != budget or profile["pending"]:
        if not provision_disk:
            raise ValueError(
                f"{host.name}: WSL disk maintenance required; contact the farm operator"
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
        raise ValueError(
            f"{host.name}: stop admissions and finish WSL disk maintenance as the "
            f"farm operator before retrying provision (required disk cap: {host.wsl_disk_gb} GiB)"
        )
    return profile


# Ubuntu 24.04 amd64 closure for the hosted completion probe, including its
# required data and runtime packages. No recommended packages or upgrades.
_COMPLETION_PACKAGES = {
    "fish": "3.7.0-1",
    "fish-common": "3.7.0-1",
    "libpcre2-32-0": "10.42-4ubuntu2.2",
    "zsh": "5.9-6ubuntu2",
    "zsh-common": "5.9-6ubuntu2",
}


def completion_shells(name: str, *, install: bool) -> str:
    """Inspect the distro packages and executable versions on a named WSL guest."""
    cross = authorities()
    hosts = cross.parse_inventory(_REPO_ROOT / "tools/cross_hosts.toml")
    host = next((item for item in hosts if item.name == name), None)
    if host is None or not host.wsl_distribution or not host.install_system_packages:
        raise ValueError(f"{name}: expected a WSL guest approved for distro packages")
    transport = cross.SSHTransport(host)
    transport.shell_command(
        'set -eu; . /etc/os-release; test "$ID:$VERSION_ID:$(dpkg --print-architecture)" = ubuntu:24.04:amd64'
    )
    packages = _COMPLETION_PACKAGES
    query = (
        "dpkg-query -W -f='${Package}=${Version} ${db:Status-Status}\\n' "
        + shlex.join(list(packages))
        + " 2>/dev/null || test $? = 1"
    )

    def missing() -> list[str]:
        present = set(transport.shell_command(query).splitlines())
        return sorted(
            f"{key}={version}"
            for key, version in packages.items()
            if f"{key}={version} installed" not in present
        )

    needed = missing()
    if install and needed:
        transport.shell_command(worker_slots_idle_script(host))
        apt = "apt-get --no-install-recommends --no-upgrade --no-remove"
        args = "install " + shlex.join(needed)
        plan = transport.shell_command(f"LC_ALL=C {apt} -s {args}")
        actions = sorted(
            fields[1] + "=" + fields[2].removeprefix("(")
            for line in plan.splitlines()
            if (fields := line.split()) and fields[0] == "Inst" and len(fields) >= 3
        )
        if (
            actions != needed
            or f"0 upgraded, {len(needed)} newly installed, 0 to remove" not in plan
        ):
            raise ValueError(f"{name}: unexpected package transaction\n{plan}")
        print(f"{name}: installing {', '.join(needed)}", file=sys.stderr, flush=True)
        # Have apt check the actual archives again before handing any to dpkg.
        guard = (
            'test "$(while read -r deb; do dpkg-deb --show '
            "--showformat='${Package}=${Version}\\n' "
            '"$deb"; done | LC_ALL=C sort)" = ' + shlex.quote("\n".join(needed))
        )
        command = (
            "env",
            "DEBIAN_FRONTEND=noninteractive",
            *shlex.split(apt),
            "-y",
            "-o",
            f"DPkg::Pre-Install-Pkgs::={guard}",
            "install",
            *needed,
        )
        transport.wsl_root_command(
            worker_slots_idle_script(host, command=command), timeout=300
        )
        needed = missing()
    if needed:
        raise ValueError(f"{name}: missing {', '.join(needed)}")
    versions = transport.shell_command("fish --version && zsh --version")
    return f"{name}\n{versions}"


def cargo_tools(name: str, *, install: bool) -> str:
    """Inspect or install the approved Cargo tools of a named farm host.

    They live alone in ``cargo-tools`` under the custody root, which no farm
    shell has on its PATH. Cargo replaces a tool there when its pin moves.
    """
    cross = authorities()
    hosts = cross.parse_inventory(_REPO_ROOT / "tools/cross_hosts.toml")
    host = next((item for item in hosts if item.name == name), None)
    if host is None or not host.cargo_tools:
        raise ValueError(f"{name}: expected a farm host approved for Cargo tools")
    unpinned = [tool for tool, version in host.cargo_tools if not version]
    if unpinned:
        raise ValueError(
            f"{name}: no pinned version for {', '.join(unpinned)}; state the newest "
            "release that is at least 7 days old in tools/cross_hosts.toml"
        )
    transport = cross.SSHTransport(host)
    root = str(PurePosixPath(host.custody_root) / "cargo-tools")

    def missing() -> list[tuple[str, str]]:
        listed = transport.shell_command(
            remote_argv(host, ["cargo", "install", "--list", "--root", root])
        ).splitlines()
        return [
            (tool, version)
            for tool, version in host.cargo_tools
            if f"{tool} v{version}:" not in listed
        ]

    needed = missing()
    if install:
        for tool, version in needed:
            print(f"{name}: installing {tool} {version}", file=sys.stderr, flush=True)
            # The checkout selects the pinned Rust toolchain.
            build = remote_argv(
                host,
                [
                    *("cargo", "install", "--locked", "--root", root),
                    *("--version", version, tool),
                ],
                cwd=host.checkout,
            )
            transport.shell_command(
                worker_slots_idle_script(host, command=("sh", "-c", build)),
                timeout=3600,
            )
        needed = missing()
    if needed:
        raise ValueError(
            f"{name}: missing {', '.join(' '.join(tool) for tool in needed)}"
        )
    versions = "\n".join(" ".join(tool) for tool in host.cargo_tools)
    return f"{name}: {root}/bin\n{versions}"


def miri(name: str, *, install: bool) -> str:
    """Inspect or install Miri on a named farm host.

    rustup installs the nightly of ``config/rust_nightly_toolchain.txt`` beside
    the host's other toolchains and removes each other dated nightly, so a moved
    pin leaves nothing behind. ``cargo miri setup`` then builds the standard
    library that Miri interprets. rustup itself and the default stay as they are.
    """
    cross = authorities()
    hosts = cross.parse_inventory(_REPO_ROOT / "tools/cross_hosts.toml")
    host = next((item for item in hosts if item.name == name), None)
    if host is None or not host.install_miri:
        raise ValueError(f"{name}: expected a farm host approved for Miri")
    pin = _REPO_ROOT / "config/rust_nightly_toolchain.txt"
    nightly = pin.read_text(encoding="utf-8").strip()
    dated = r"nightly-\d{4}-\d{2}-\d{2}"
    if re.fullmatch(dated, nightly) is None:
        raise ValueError(f"{pin}: expected one dated nightly, found {nightly!r}")
    transport = cross.SSHTransport(host)
    components = ("miri", "rust-src")
    listing = remote_argv(
        host, ["rustup", "component", "list", "--toolchain", nightly, "--installed"]
    )

    def rustup(*argv: str) -> str:
        return transport.shell_command(remote_argv(host, ["rustup", *argv])).strip()

    def missing() -> list[str]:
        # rustup exits 1 when the toolchain itself is absent.
        installed = transport.shell_command(f"{listing} 2>/dev/null || test $? = 1")
        names = installed.split()
        return [
            component
            for component in components
            if not any(
                item == component or item.startswith(component + "-") for item in names
            )
        ]

    def stale() -> list[str]:
        return [
            toolchain
            for line in rustup("toolchain", "list").splitlines()
            if re.match(dated, toolchain := line.split()[0])
            and not toolchain.startswith(nightly + "-")
        ]

    state = (rustup("--version").splitlines()[0], rustup("default"))
    needed, old = missing(), stale()
    if install:
        steps = [["rustup", "toolchain", "uninstall", toolchain] for toolchain in old]
        if needed:
            fetch = ["rustup", "toolchain", "install", nightly, "--no-self-update"]
            fetch += ["--profile", "minimal"]
            for component in components:
                fetch += ["--component", component]
            steps.append(fetch)
        steps.append(["cargo", f"+{nightly}", "miri", "setup"])
        for step in steps:
            print(f"{name}: {shlex.join(step)}", file=sys.stderr, flush=True)
            build = remote_argv(host, step, cwd=host.checkout)
            transport.shell_command(
                worker_slots_idle_script(host, command=("sh", "-c", build)),
                timeout=3600,
            )
        needed, old = missing(), stale()
        after = (rustup("--version").splitlines()[0], rustup("default"))
        if after != state:
            raise ValueError(f"{name}: rustup changed from {state} to {after}")
    if needed or old:
        raise ValueError(
            f"{name}: {nightly} lacks {', '.join(needed) or 'nothing'}; "
            f"stale nightlies: {', '.join(old) or 'none'}"
        )
    version = rustup("run", nightly, "cargo", "miri", "--version")
    return f"{name}: {nightly}\n{version}\n{state[0]}\ndefault: {state[1]}"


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
    """Admit the physical image growth for one proof build.

    The guest's disk is a sparse image on this machine's disk, so the guest's
    own df counts room that may not exist: on 2026-12-08 the guest showed 54
    GB free while the Mac volume under the image had 19 GiB. Guest writes
    allocate image blocks here; guest frees return through discard (fstrim).
    """
    from molt.disk_capacity import require_storage_capacity

    require_storage_capacity(
        (host.lima_dir,),
        kind="cargo-target",
        additional_bytes=host.proof_build_gb * 1024**3,
    )


def lima_backing_deficit(
    host: cross_run.Host,
    transport: cross_run.SSHTransport,
    *,
    admit: Callable[[], None] | None = None,
) -> int:
    from molt.disk_capacity import DiskCapacityError

    require_room = admit or (lambda: require_lima_backing_room(host))
    try:
        require_room()
        return 0
    except DiskCapacityError as refusal:
        if (
            host.custody_root is None
            or not refusal.rejected
            or refusal.rejected[0].error is not None
            or refusal.rejected[0].available_bytes is None
        ):
            raise

    discard = shlex.join(lima_discard_argv(host.custody_root))
    print(transport.shell_command(discard, timeout=_RETIREMENT_TIMEOUT_S))
    try:
        require_room()
        return 0
    except DiskCapacityError as refusal:
        if not refusal.rejected:
            raise
        (probe,) = refusal.rejected
        if probe.error is not None or probe.available_bytes is None:
            raise
        return probe.required_bytes - probe.available_bytes


class WslShortfall(ValueError):
    """Only a measured headroom deficit may request a collector run."""


def require_wsl_headroom(
    host: cross_run.Host, used: int, growth_bytes: int | None = None
) -> int:
    """df's used blocks include the host-owned Cargo/uv caches on this root
    filesystem. Reserve a whole proof build before shrinking, installing or
    running."""
    if host.wsl_disk_gb is None:
        raise ValueError(f"{host.name}: missing WSL disk budget")
    if growth_bytes == 0:
        return used
    if growth_bytes is None:
        growth_bytes = host.proof_build_gb * 1024**3
    if used + growth_bytes > host.wsl_disk_gb * 1024**3:
        raise WslShortfall(
            f"{host.name}: {used} used bytes plus {growth_bytes / 1024**3:g} GiB proof headroom "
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


def admit_wsl_host(
    host: cross_run.Host,
    transport: cross_run.SSHTransport,
    *,
    growth_bytes: int | None = None,
) -> None:
    """Admit the profile and guest once per instance and guest state; check
    disk headroom on every run.

    A run whose facts match the stored key skips the Windows profile read and
    the systemd/udev check (20.7 s of a measured 56 s start, 2026-12-07). The
    key also covers this inventory row, so an inventory edit re-admits.
    """
    instance, size, stamps, used, *stored = transport.shell_command(
        _wsl_admission_facts_script(host)
    ).splitlines()
    require_wsl_headroom(host, int(used) * 1024, growth_bytes)
    row = json.dumps(asdict(host), sort_keys=True, default=str)
    key = hashlib.sha256(
        "\0".join((instance, size, stamps, row)).encode("utf-8")
    ).hexdigest()
    if stored == [key]:
        return
    admit_wsl_profile(host, transport, growth_bytes=growth_bytes)
    admit_wsl_guest(host, transport)
    path = shlex.quote(str(PurePosixPath(host.remote_dir) / WSL_ADMISSION_FILE))
    # A candidate and its base replay admit at once. Each writes its own
    # temporary file: with one shared name the second rename found nothing.
    transport.shell_command(
        f"set -eu\nmkdir -p {shlex.quote(host.remote_dir)}\n"
        f"partial=$(mktemp {path}.XXXXXX)\n"
        "trap 'rm -f \"$partial\"' EXIT\n"
        f'printf \'%s\\n\' {key} > "$partial"\nmv -- "$partial" {path}'
    )


def worker_slots_idle_script(
    host: cross_run.Host, *, command: Sequence[str] = ("true",)
) -> str:
    """A shell command that fails while any worker slot holds its lock.

    Every slot (`_acquire_worker_slot`) has its own lock file; a check of the
    first one alone let maintenance stop the distro under a run in another
    slot. A slot removed from the inventory may still hold its lock.
    """
    stage = shlex.quote(host.remote_dir)
    # Hold every lock through the command. A new sweep can start between a
    # point-in-time idle probe and a package transaction.
    return (
        f"( set -- {shlex.join(command)}; "
        f"for lock in {stage}/trunk-worker.lock {stage}/trunk-worker.*.lock; do "
        'if test -f "$lock"; then set -- flock -n "$lock" "$@"; fi; done; "$@" )'
    )


def provision_wsl_guest(host, transport) -> dict:
    # Refuse configuration while a farm proof owns a slot.
    transport.shell_command(worker_slots_idle_script(host))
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
        raise ValueError(
            f"{host.name}: WSL boot configuration requires a restart. "
            "Stop admissions, drain the distribution, and have the farm operator restart it."
        )
    return {
        **admit_wsl_guest(host, transport),
        "packages_installed": installed,
        "config_changed": state["changed"],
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
    if host.lima_vm is not None and lima_backing_deficit(host, transport):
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
    """A read-only native macOS or Windows worker observation."""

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


def macos_probe() -> str:
    """Define ``molt_probe PID``, which prints one ProcessProbe JSON line.

    Every printed value is digits, hex, a state letter or a timestamp, so
    printf needs no JSON escaping. A missing pid prints empty state and start.
    """
    # kern.boottime moves with sleep and clock steps: diagnostic only.
    return r"""molt_probe() {
 state=$(ps -o stat= -p "$1" 2>/dev/null || true)
 started=$(LC_ALL=C TZ=UTC ps -o lstart= -p "$1" 2>/dev/null || true)
 boot=$(sysctl -n kern.boottime | sed 's/^{ sec = \([0-9]*\),.*/\1/')
 printf '{"pid":%s,"state":"%s","started":"%s","instance":"","instance_started_at":"%s"}\n' "$1" "$(echo $state)" "$(echo $started)" "$(date -u -r "$boot" +%Y-%m-%dT%H:%M:%SZ)"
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


CANCEL_GRACE_S: Final = 20
TERMINAL_RECORD: Final = "terminal.json"
SERVICE_TERMINAL_RECORD: Final = "terminal.json.pending"
# Bound admission and every command, even after its collector disappears.
# A launched run ends this long after its `launch_attempted_at`.
ORPHANED_RUN_AGE = timedelta(hours=12)


def stage_nonce(stage: str) -> str:
    match = re.fullmatch(r"molt-cross-([0-9a-f]{32})", PurePosixPath(stage).name)
    if match is None:
        raise ValueError("farm service requires a nonce-owned stage")
    return match[1]


def farm_service(stage: str) -> str:
    return f"molt-trunk-{stage_nonce(stage)}.service"


def user_service_environment() -> str:
    # A CIM-launched WSL shell has no login session environment. Logind
    # supplies the runtime directory of the existing per-user manager.
    return (
        'XDG_RUNTIME_DIR=$(loginctl show-user "$(id -u)" '
        "--property=RuntimePath --value)\n"
        'test -n "$XDG_RUNTIME_DIR"\n'
        "export XDG_RUNTIME_DIR\n"
    )


def slot_workspace(host: cross_run.Host, index: int, stage: str) -> PurePosixPath:
    """One service owns exactly one private directory in its numbered mount."""
    if not host.custody_root or index not in range(host.max_workers):
        raise ValueError(f"{host.name}: invalid worker slot {index}")
    return PurePosixPath(host.custody_root, "slots", str(index), stage_nonce(stage))


def place_slot_outputs(
    host: cross_run.Host, index: int, stage: Path, checkout: Path, env: dict[str, str]
) -> Path:
    from molt.dx import SCRATCH_STORAGE_ENV, scratch_root

    workspace = Path(slot_workspace(host, index, str(stage)))
    mount = workspace.parent
    device = mount.stat().st_dev
    loop = Path(f"/sys/dev/block/{os.major(device)}:{os.minor(device)}")
    image = mount.parent / ".images" / f"slot-{index}.img"
    if (
        mount.resolve() != mount
        or not mount.is_mount()
        or not (loop / "loop/backing_file").is_file()
        or (loop / "loop/backing_file").read_text(encoding="utf-8").strip()
        != str(image)
        or image.stat().st_size != host.slot_image_bytes
        or int((loop / "size").read_text(encoding="ascii")) * 512
        != host.slot_image_bytes
    ):
        raise ValueError(
            f"{host.name} slot {index}: expected {host.slot_image_bytes} byte "
            f"image {image} mounted at {mount}"
        )
    workspace.mkdir(mode=0o700)
    target = str(workspace / "cargo")
    env.update(
        CARGO_TARGET_DIR=target,
        MOLT_DIFF_CARGO_TARGET_DIR=target,
        MOLT_RUN_WORKSPACE=str(workspace),
    )
    env[SCRATCH_STORAGE_ENV] = f"disk:{workspace}"
    scratch = scratch_root(checkout, env, create=True)
    # DX already created the artifact's scratch container inside this
    # private run. Unix socket names cannot also afford the checkout key.
    temporary = scratch.parent
    if not temporary.is_relative_to(workspace):
        raise ValueError(f"slot scratch outside its workspace: {temporary}")
    env.update(
        TMPDIR=str(temporary),
        TEMP=str(temporary),
        TMP=str(temporary),
        MOLT_DIFF_ROOT=str(scratch / "diff"),
        MOLT_DIFF_TMPDIR=str(temporary),
    )
    return workspace


def slot_retirement(host: cross_run.Host, stage: str) -> str:
    """Remove only this service's directory, after its descendants close."""
    if host.slot_image_bytes is None:
        return ":"
    marker = shlex.quote(str(PurePosixPath(stage) / "worker-slot.json"))
    cases = " ".join(
        f"{i}) tree={shlex.quote(str(slot_workspace(host, i, stage)))} ;;"
        for i in range(host.max_workers)
    )
    # Unlink needs permissions on the parent, never on a potentially
    # shared hardlink. Repair only the stopped service's exact tree on error.
    return f"""if test -f {marker}; then
case $(cat {marker}) in {cases} null) tree= ;; *) exit 1 ;; esac
if test -n "$tree" && ! rm -rf --one-file-system -- "$tree" 2>/dev/null; then
  find "$tree" -xdev -type d ! -perm -700 -exec chmod u+rwx -- {{}} ';'
  rm -rf --one-file-system -- "$tree"
fi
fi"""


def linux_worker_service(
    host: cross_run.Host,
    argv: list[str],
    directory: str,
    stage: str,
    *,
    acknowledge_start: bool = True,
) -> list[str]:
    """Start one user service whose lifetime includes every worker descendant."""
    stage_path = PurePosixPath(stage)
    identity = shlex.quote(str(stage_path / "worker.identity"))
    identity_publication = (
        f"""printf '{{"ReturnValue":0,"ProcessId":%s}}\\n' "$$" > {identity}.partial
mv -- {identity}.partial {identity}
"""
        if acknowledge_start
        else ""
    )
    body = f"""set -eu
exec </dev/null >>{shlex.quote(str(stage_path / "worker.log"))} 2>&1
{identity_publication}{posix_path_head(host)}
cd {shlex.quote(directory)}
exec {shlex.join(argv)}
"""
    pending = shlex.quote(str(stage_path / SERVICE_TERMINAL_RECORD))
    terminal = shlex.quote(str(stage_path / TERMINAL_RECORD))
    # ExecStopPost runs after the worker and its descendants have stopped.
    # A collector using the launcher PID can also trust this publication.
    finish = f"if test -f {pending}; then mv -- {pending} {terminal}; fi"
    # Publish first so a slow removal cannot lose a result. Collection
    # observes the service stop, then retries an interrupted retirement.
    finish = f"set -eu; {finish}; {slot_retirement(host, stage)}"
    publish = shlex.join(["/bin/sh", "-c", finish])
    from molt.host_capacity import MemoryEnforcement

    # The worker makes one cgroup for each lease below its own. The kernel can
    # stop one gate there, and the unit must go on (systemd.service(5)).
    delegation = (
        ("--property=Delegate=memory", "--property=OOMPolicy=continue")
        if host.memory_enforcement is MemoryEnforcement.CGROUP
        else ()
    )
    return [
        "systemd-run",
        "--user",
        "--quiet",
        "--collect",
        "--expand-environment=no",
        *(("--wait",) if host.wsl_distribution or not acknowledge_start else ()),
        f"--unit={farm_service(stage)}",
        f"--description={farm_service(stage)}",
        f"--property=RuntimeMaxSec={int(ORPHANED_RUN_AGE.total_seconds())}s",
        f"--property=TimeoutStopSec={CANCEL_GRACE_S}s",
        "--property=KillMode=control-group",
        "--property=Type=exec",
        "--property=ExitType=main",
        "--property=NotifyAccess=all",
        "--property=FileDescriptorStoreMax=1",
        "--property=FileDescriptorStorePreserve=no",
        *delegation,
        f"--property=ExecStopPost={publish}",
        "/bin/sh",
        "-c",
        body,
    ]


def wsl_launch_script(
    host: cross_run.Host, argv: list[str], directory: str, stage: str
) -> str:
    # --wait keeps the CIM-launched wsl.exe client around for the whole
    # service stop, so WSL cannot stop the distro during descendant cleanup.
    return (
        "set -eu\n"
        + user_service_environment()
        + "exec "
        + shlex.join(linux_worker_service(host, argv, directory, stage))
        + "\n"
    )


def detached_script(host, argv: list[str], directory: str, stage: str) -> str:
    """Print the launcher acknowledgement, then the worker's ProcessProbe.

    The worker's terminal data, never the launcher, proves completion. Windows
    API contract: Create returns 0 and an out ProcessId. See Microsoft's
    Win32_Process.Create documentation; CIM avoids the OpenSSH session job.
    """
    cross = authorities()
    require_process = (
        "if ($result.ReturnValue -ne 0 -or $result.ProcessId -le 0) "
        '{ throw "CIM creation refused: $($result.ReturnValue)" }; '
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
            + require_process
            + "$result | Select-Object ReturnValue,ProcessId | ConvertTo-Json -Compress; "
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
            + require_process
            + "do { $alive=[bool](Get-Process -Id $result.ProcessId -ErrorAction SilentlyContinue); "
            f"{wsl} test -s {identity}; "
            f"if ($LASTEXITCODE -eq 0) {{ {wsl} cat {identity}; exit $LASTEXITCODE }}; "
            "Start-Sleep -Milliseconds 250 } while ($alive)"
        )
    if host.launcher == cross.DetachedLauncher.POSIX_SESSION:
        if host.os is cross.HostOS.LINUX:
            identity = shlex.quote(str(PurePosixPath(stage) / "worker.identity"))
            unit = shlex.quote(farm_service(stage))
            return (
                "set -eu\n"
                + user_service_environment()
                + (
                    lima_launch_lock(stage)
                    + f"test ! -L {identity}; test ! -s {identity}\n"
                    if host.lima_vm
                    else ""
                )
                + shlex.join(linux_worker_service(host, argv, directory, stage))
                + "\n"
                + f"until test -s {identity}; do\n"
                + f"systemctl --user is-active --quiet {unit} || test -s {identity}\n"
                + "sleep 0.1; done\n"
                + f"cat {identity}\n"
            )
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
            f"set -eu\n{macos_probe()}pid=$({launch})\n"
            'printf \'{"ReturnValue":0,"ProcessId":%s}\\n\' "$pid"\n'
            'molt_probe "$pid"\n'
        )
    raise ValueError(f"{host.name}: no admitted detached launcher")


def acknowledge(raw: str) -> tuple[int, ProcessProbe | None]:
    """The launcher's process id and the worker's launch-time identity.

    Linux services acknowledge a launch without a process snapshot.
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
    result = _COMMANDS.run(
        argv, cwd=cwd, timeout=timeout, capture_output=True, text=True, encoding="utf-8"
    )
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
import json,pathlib,sys
root=pathlib.Path.cwd()
sys.path[:0]=[str(root),str(root/'src')]
from tools.proof_plan import ProofPlan,_topological_commands
from tools.toolchain_env import selected_toolchains
plan=ProofPlan.load()
explicit=sys.argv[1:2]==['--toolchains']
cells=[] if explicit else sys.argv[1:]
commands={c.id:c for cell in cells for c in _topological_commands(plan,command_id=cell)}
names=sys.argv[2:] if explicit else selected_toolchains(plan,commands=cells,family=None,matrix_cell=None,toolchains=[])
print(json.dumps({'toolchains':names,'commands':{k:dict(v.data) for k,v in commands.items()}}))
"""


def describe_argv(cells: list[str], toolchains: list[str] | None) -> list[str]:
    """The subject's selected commands and toolchains, printed as one JSON line."""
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


def under_registry_lock(host: cross_run.Host, script: str) -> str:
    """``script`` run while holding the host checkout's worktree registry.

    ``git worktree add`` writes a null HEAD into ``.git/worktrees/<id>`` before
    the real one. A sibling that walks every ref in that window (``bundle
    verify``, ``bundle unbundle``, ``fetch``) dies on "bad object" and reports
    its prerequisites as not connected (2026-12-24: a candidate and its base
    replay prepared one checkout one second apart, and the base was refused).
    Every writer of the registry takes this lock: both adds, the bundle import
    and the retirement's listing and removals. It ends with the subshell,
    before the run starts. Provision's ``git fetch`` walks the refs outside
    it; a null HEAD there fails loudly and a retry clears it (HF-1126).

    Only Linux hosts run concurrent runs on one checkout and ship ``flock``.
    A lock that cannot be taken stops the script: it never runs unlocked.
    """
    if host.os is not authorities().HostOS.LINUX:
        return script
    held = shlex.quote(host.checkout)
    return f"(\nexec 9<{held} || exit 1\nflock -x 9 || exit 1\n{script}\n)"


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
    commands = [remote_argv(host, argv) for argv in (*imports, *adds)]
    if not host.is_windows:
        # Reserve stdout for the description even when an import prints ids.
        commands = [f"({command}) >&2" for command in commands]
        commands = ["set -e", under_registry_lock(host, "\n".join(commands))]
    script = "\n".join([*commands, then])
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
        script = worker_slots_idle_script(host) + " && echo idle || echo busy"
    state = transport.shell_command(script)
    if state not in {"idle", "busy"}:
        raise ValueError(f"unexpected worker-slot probe result: {state!r}")
    return state == "busy"


# Probe the same locks as admission. Durations streams show the last test
# each stage finished without trying to attribute a lock to a process ID.
_STATUS_SCRIPT = r"""set -u
R=$1 W=$2 now=$(date +%s)
shift 2
for f in "$@" "$W"/*.lock; do
  test -f "$f" || continue
  if flock -n "$f" true; then state=free; else state=held; fi
  printf 'lock\t%s\t%s\n' "$f" "$state"
done
for t in "$R"/*.queue/*.ticket "$W"/*.queue/*.ticket; do
  test -e "$t" || continue
  flock -n "$t" true || printf 'ticket\t%s\n' "$t"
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
        raise ValueError(f"{name!r} is no Linux SSH farm host")
    # The worker resolves host-work through the artifact root, which a farm
    # binds to its custody root (molt.dx.control_state_dir).
    work = PurePosixPath(host.custody_root) / SCRATCH_DIRNAME / HOST_WORK_DIRNAME
    transport = transport or cross.SSHTransport(host)
    locks = [path.as_posix() for path in worker_slot_locks(host)]
    locks.extend(
        str(Path(host.remote_dir) / name)
        for name in (RUN_LOCK, PRECHECK_RUN_LOCK, POSTSUBMIT_RUN_LOCK)
    )
    output = transport.shell_command(
        "set -- "
        + shlex.join([host.remote_dir, str(work), *locks])
        + "\n"
        + _STATUS_SCRIPT
    )
    holders: dict[str, str] = {}
    tickets: list[str] = []
    streams: list[str] = []
    for line in output.splitlines():
        kind, _, rest = line.partition("\t")
        fields_ = rest.split("\t")
        if kind == "lock":
            holders[fields_[0]] = fields_[1]
        elif kind == "ticket":
            tickets.append(fields_[0])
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
        lines.append(f"  {lock}: {held}")
    # Ticket names sort by projected finish, then arrival.
    for ticket in sorted(tickets, key=lambda item: Path(item).name):
        lines.append(f"  queued {ticket}")
    lines += [f"  last finished {stream}" for stream in streams]
    git = ["git", "-C", str(_REPO_ROOT)]
    green = _COMMANDS.run(
        [*git, "rev-parse", "--verify", "--quiet", LAST_GREEN_REF],
        cwd=_REPO_ROOT,
        capture_output=True,
        text=True,
        timeout=180,
        encoding="utf-8",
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


def reclaim_only(cells: list[str], landing: dict | None) -> bool:
    """Only a serialized, command-free exec can enter below the build floor."""
    return bool(
        cells == ["landing"]
        and landing is not None
        and landing.get("purpose") == authorities().FarmPurpose.EXEC.value
        and landing.get("gates") == []
        and landing.get("toolchains") == []
        and landing.get("keep_going") is False
        and type(landing.get("reclaim_bytes")) is int
        and landing["reclaim_bytes"] >= 0
    )


@dataclass(frozen=True, slots=True)
class FarmDemand:
    """Storage and exclusion effects of the exact gate set on the wire.

    CPU and memory remain per batch. A mixed run must protect every writer
    until its last child closes, even if its first checks are read-only.
    """

    access: CargoTargetAccess
    reclaim_bytes: int | None = None
    build_bytes: int | None = None

    @classmethod
    def selected(cls, cells: list[str], landing: dict | None) -> FarmDemand:
        from tools.proof_plan import CargoTargetAccess
        from tools.trunk_landing import decode_gates

        if reclaim_only(cells, landing):
            assert landing is not None
            return cls(CargoTargetAccess.NONE, landing["reclaim_bytes"])
        if cells != ["landing"] or not landing or not landing.get("gates"):
            return cls(CargoTargetAccess.SHARED)
        gates = decode_gates(landing["gates"])
        measurements = landing.get("gate_resources", [None] * len(gates))
        return cls.from_gates(
            gates,
            [item.get("build_growth_bytes") if item else None for item in measurements],
            # A record from before this fact asks for one session.
            sessions=landing.get("sessions", 1),
        )

    @classmethod
    def from_gates(
        cls,
        gates: Sequence[SelectedGate],
        sizes: Sequence[int | None] | None = None,
        *,
        sessions: int = 1,
    ) -> FarmDemand:
        """``sizes`` are the recorded growths. ``sessions`` is how many pytest
        sessions run at once."""
        from tools.proof_plan import CargoTargetAccess
        from tools.molt_dev_gates import gate_build_bytes

        if not gates:
            return cls(CargoTargetAccess.SHARED)
        if sizes is not None and len(gates) != len(sizes):
            raise ValueError("growth observations differ from gate selection")
        # Guard closure retires each private workspace, so only gates that run
        # at once add up: a comparison and the pytest sessions beside it
        # (``shared_batch``). A sample is a delta of the entire slot, so it can
        # count a peer twice: the sum is a bound. Nested writes still face live
        # admission.
        growths = [
            (gate, gate_build_bytes(sizes[i] if sizes is not None else None))
            for i, gate in enumerate(gates)
            if gate.cargo_target_access is not CargoTargetAccess.NONE
        ]
        pytest = sorted(size for gate, size in growths if gate.pytest)
        compared = [size for gate, size in growths if gate.changed_differential]
        together = max(compared, default=0) + sum(pytest[-sessions:])
        peak = max([together, *(size for _gate, size in growths)])
        return cls(
            CargoTargetAccess.union([gate.cargo_target_access for gate in gates]),
            build_bytes=peak,
        )

    @property
    def builds(self) -> bool:
        from tools.proof_plan import CargoTargetAccess

        return self.access is not CargoTargetAccess.NONE

    @property
    def shared(self) -> bool:
        return self.access.shares_target

    def needs_admission(self, purpose: cross_run.FarmPurpose) -> bool:
        """Private targets still compete with comparisons for the host."""
        from molt.host_capacity import HostWorkClass

        work = purpose.work_class
        return self.shared or (
            self.reclaim_bytes is None
            and (
                work is HostWorkClass.TRY_RUN
                or work.conflicts_with(HostWorkClass.TRY_RUN)
            )
        )

    @property
    def storage_kind(self) -> Literal["cargo-target", "integration-receipts"]:
        return "cargo-target" if self.builds else "integration-receipts"

    def backing_bytes(self, host: cross_run.Host) -> int:
        """Backing reservation for a thin VM until its images are allocated."""
        from molt.disk_capacity import scratch_budget_bytes

        if self.reclaim_bytes is not None:
            return 0
        if not self.builds:
            return scratch_budget_bytes({})
        return (
            self.build_bytes
            if self.build_bytes is not None
            else host.proof_build_gb * 1024**3
        )


def add_cost_argument(parser: argparse.ArgumentParser) -> None:
    def positive_seconds(value: str) -> int:
        seconds = int(value)
        if seconds < 1:
            raise argparse.ArgumentTypeError("expected seconds must be positive")
        return seconds

    parser.add_argument(
        "--expected-seconds",
        type=positive_seconds,
        help="estimate the work of an unseen command for worker slot ordering",
    )


def _launch_sources(repo: Path, subject: str, *, integration: bool) -> tuple[str, str]:
    """Select a bundle tip covering both worktrees and the policy to execute."""
    tip = exact_commit("HEAD", repo)
    if checked(
        ["git", "-C", str(repo), "status", "--porcelain", "--untracked-files=no"]
    ):
        raise ValueError("commit controller changes before a farm run")
    controller = tip
    if integration:
        from tools.controller_source import execution_commit

        controller = execution_commit(repo, tip)
    for revision in dict.fromkeys((subject, controller)):
        if revision != tip:
            checked(
                ["git", "-C", str(repo), "merge-base", "--is-ancestor", revision, tip]
            )
    return tip, controller


def start(
    args: argparse.Namespace,
    *,
    landing: dict | None = None,
    repo: Path = _REPO_ROOT,
) -> Path:
    cross = authorities()
    host = selected_host(
        args.inventory, args.host, args.cell, landing=landing is not None
    )
    subject = exact_commit(args.commit, repo)
    tip, controller = _launch_sources(
        repo,
        subject,
        integration=landing is not None
        and landing["purpose"]
        in (
            cross.FarmPurpose.LANDING.value,
            cross.FarmPurpose.PRECHECK.value,
        ),
    )
    transport = cross.SSHTransport(host)
    checkout, control = host_paths(host, transport._nonce)
    demand = FarmDemand.selected(args.cell, landing)
    maintenance = demand.reclaim_bytes is not None
    if maintenance and host.os is not cross.HostOS.LINUX:
        raise ValueError("serialized reclaim requires a Linux worker slot")
    if host.wsl_distribution:
        try:
            admit_wsl_host(host, transport, growth_bytes=demand.backing_bytes(host))
        except WslShortfall as exc:
            from tools.trunk_landing import reclaim_remote

            if maintenance:
                raise
            reclaim_remote(repo, host.name, reason=str(exc))
            admit_wsl_host(host, transport, growth_bytes=demand.backing_bytes(host))
    from molt.disk_capacity import BuildVolume, require_build_capacity
    from molt.dx import artifact_root

    run_id = datetime.now(UTC).strftime("%Y%m%dT%H%M%SZ") + "-" + transport._nonce
    artifact = artifact_root(repo)
    runs = artifact / "evidence" / "trunk-loop"
    run_root = runs / subject / host.name / "runs" / run_id
    if demand.builds:
        require_build_capacity((run_root,), artifact_root=artifact)
    elif not maintenance:
        from molt.disk_capacity import require_scratch_capacity

        require_scratch_capacity((run_root,), artifact_root=artifact)
    from tools.git_identity import merge_base

    base = merge_base(
        subject,
        "origin/main",
        run_git=lambda args: checked(["git", "-C", str(repo), *args]),
    )
    run_root.mkdir(parents=True, exist_ok=False)
    # A synchronous caller holds the starter lease through collection.
    # Releasing it by any exit path hands the run to its detached owner.
    with contextlib.ExitStack() as starter:
        owner = getattr(args, "owner", None)
        (owner if owner is not None else starter).enter_context(
            collector_lease(run_root / "run.json", lease=STARTER_LEASE)
        )
        created = datetime.now(UTC)
        snapshot = asdict(host)
        enforcement = snapshot.pop("memory_enforcement")
        batch_cpus = snapshot.pop("batch_cpus")
        # Setup alone reads the provisioning approvals. A record without them
        # stays readable by a controller that predates an approval.
        for approval in ("cargo_tools", "install_miri"):
            snapshot.pop(approval)
        record = {
            "schema": SCHEMA,
            "commit": subject,
            "base_commit": base,
            "controller_commit": controller,
            "host": snapshot,
            "memory_enforcement": enforcement,
            "batch_cpus": batch_cpus,
            "nonce": transport._nonce,
            "stage": transport.execution_dir,
            "checkout": checkout,
            "controller": control,
            "cells": args.cell,
            "run_id": run_id,
            "created_at": created.isoformat(),
            "arrived_at": getattr(args, "limit", RunLimit())
            .arrive(created)
            .isoformat(),
            "state": RunState.PREPARING,
        }
        if (estimate := getattr(args, "expected_seconds", None)) is not None:
            record["cost_seconds"] = estimate
        if (bound := getattr(args, "limit", RunLimit()).bound_left()) is not None:
            record["try_seconds_left"] = bound
        if (left := getattr(args, "limit", RunLimit()).run_left()) is not None:
            record["try_run_seconds_left"] = left
        record_path = run_root / "run.json"
        if landing is not None:
            record["landing"] = landing
            if placement := getattr(args, "placement", None):
                record["placement"] = placement
        backing = (
            BuildVolume.at(host.lima_dir)
            if host.lima_vm is not None and not maintenance
            else None
        )
        if backing is not None:
            record["lima_backing_device"] = backing.device
        marker = _open_run_marker(record_path)
        marker.parent.mkdir(parents=True, exist_ok=True)
        marker.write_text(
            record_path.relative_to(record_path.parents[4]).as_posix(),
            encoding="utf-8",
        )
        _write_run_record(record_path, record)
        print(f"trunk-loop: recovery record {record_path}", flush=True)
        try:
            if backing is not None:
                from tools.trunk_landing import wait_for_holder

                _release_terminal_holds(backing, runs, host.name)
                growth = demand.backing_bytes(host)

                def reserve() -> None:
                    wait_for_holder(
                        try_reserve,
                        purpose=cross.FarmPurpose(landing["purpose"])
                        if landing is not None
                        else cross.FarmPurpose.EXEC,
                        limit=getattr(args, "limit", RunLimit()),
                    )

                def try_reserve() -> None:
                    backing.reserve_lima(
                        subject,
                        run_id,
                        host.lima_dir,
                        growth,
                        kind=demand.storage_kind,
                        pool=lima_slot_pool(backing, runs, host, demand),
                    )

                if deficit := lima_backing_deficit(host, transport, admit=reserve):
                    # Stage the exact controller on a command-free worker. A
                    # resident checkout may predate the current collector.
                    from tools.trunk_landing import reclaim_remote

                    reclaim_remote(
                        repo,
                        host.name,
                        reason="Lima backing shortfall",
                        deficit=deficit,
                    )
                    reserve()
            # Transfer custody before even the first worktree can be created.
            if owner is not None:
                start_retirement(record_path, inventory_path=args.inventory_path)
            getattr(args, "limit", RunLimit()).report(TryPhase.WAITING, PLACEMENT_WAIT)
            script = _prepare_launch(
                args,
                host,
                transport,
                record,
                record_path,
                run_root,
                repo,
                landing,
                tip,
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
            _write_run_record(record_path, record)
            raise
        # From here a worker may exist, so a dead starter no longer abandons.
        # Its end is set now: the service deadline bounds the worker, so a
        # run still launched ORPHANED_RUN_AGE after this stamp is ended by
        # explicit host recovery.
        launched = datetime.now(UTC)
        record["launch_attempted_at"] = launched.isoformat()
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
            if backing is not None:
                # SSH can lose the acknowledgement before or after launch.
                # Close only when the guest's launch fence proves absence.
                with contextlib.suppress(
                    OSError, RuntimeError, ValueError, subprocess.SubprocessError
                ):
                    _collect_live(record_path, record)
            raise
        transition(
            record,
            RunState.LAUNCHED,
            launcher_pid=pid,
            worker=asdict(worker) if worker is not None else None,
            launched_at=datetime.now(UTC).isoformat(),
        )
        write_json(record_path, record)
        owner = farm_service(record["stage"]) if host.os is cross.HostOS.LINUX else pid
        print(
            f"trunk-loop: launched {host.name} worker {owner}; "
            f"collect --record {record_path}",
            flush=True,
        )
        return record_path


def source_bundle_base(
    repo: Path, host: cross_run.Host, transport: cross_run.SSHTransport, tip: str
) -> str | None:
    from tools.molt_dev_queue import LAST_GREEN_REF

    # The transport tip contains both the subject and the controller.
    # The host can have objects past its checkout HEAD from earlier runs.
    git = ["git", "-C", str(repo)]
    parent = checked([*git, "rev-list", "--parents", "-1", tip]).split()[1:2]
    green = checked(
        [
            *git,
            "for-each-ref",
            "--merged",
            tip,
            "--format=%(refname) %(objectname)",
            LAST_GREEN_REF,
        ]
    ).splitlines()
    qualified = [
        row.removeprefix(LAST_GREEN_REF + " ")
        for row in green
        if row.startswith(LAST_GREEN_REF + " ")
    ]
    candidates = [tip, *parent, *qualified]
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
    if tip in remote:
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
    tip: str,
) -> str:
    """Everything before the launch command; returns the launch script."""
    from concurrent.futures import ThreadPoolExecutor

    cross = authorities()
    subject, controller = record["commit"], record["controller_commit"]
    checkout, control = record["checkout"], record["controller"]
    # Independent remote calls (the stage, the host's Git donor) run together.
    with ThreadPoolExecutor(max_workers=2) as pool:
        stage = pool.submit(transport.prepare)
        donor = pool.submit(source_bundle_base, repo, host, transport, tip)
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
    write_json(record_path, record)
    pushed = [record_path]
    path_type = PureWindowsPath if host.is_windows else PurePosixPath
    argv = checkout_python(
        host_uv(host),
        str(path_type(control) / "tools" / "trunk_loop.py"),
        "_service-worker" if host.os is cross.HostOS.LINUX else "_worker",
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


def arrival_ns(record: Mapping[str, str]) -> int:
    """When the run's work asked for the host. A base replay of a try asked
    when its candidate did."""
    return int(datetime.fromisoformat(record["arrived_at"]).timestamp() * 1e9)


def record_enforcement(record: dict) -> MemoryEnforcement:
    from molt.host_capacity import MemoryEnforcement

    return MemoryEnforcement(record.get("memory_enforcement", MemoryEnforcement.GUARD))


def record_host(record: dict):
    cross = authorities()
    data = dict(record["host"])
    data["os"] = cross.HostOS(data["os"])
    data["launcher"] = cross.DetachedLauncher(data["launcher"])
    data["proof_cells"] = tuple(data["proof_cells"])
    data["gate_purposes"] = tuple(map(cross.FarmPurpose, data["gate_purposes"]))
    data["memory_enforcement"] = record_enforcement(record)
    data["batch_cpus"] = record.get("batch_cpus")
    return cross.Host(**data)


def transfer_for_record(record: dict):
    return transfer_for_host(record, record_host(record))


def transfer_for_host(
    record: dict, host: cross_run.Host
) -> tuple[cross_run.Host, cross_run.SSHTransport]:
    """The run's transport on ``host``, whose paths must match the record's."""
    cross = authorities()
    if record.get("schema") != SCHEMA or not re.fullmatch(
        r"[0-9a-f]{32}", record.get("nonce", "")
    ):
        raise ValueError("invalid run recovery record")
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


class RunSuperseded(RunCancelled):
    """The collector observed that the owner no longer needs this run."""


class ResultArchiveUnusable(ValueError):
    """The terminal archive is missing or its bytes differ from the receipt."""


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
CANCEL_REQUEST = "cancel.json"
# Held through launch and, for a landing, until its caller leaves collection.
STARTER_LEASE = "starter.lock"


@contextlib.contextmanager
def collector_lease(
    record_path: Path, *, lease: str = COLLECTOR_LEASE
) -> Iterator[None]:
    """Hold one of the run's leases while this process acts on the run.

    The OS releases the lock when the holder exits by any path, SIGKILL
    included, so a free lease proves its holder is gone (`lease_state`).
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


class LeaseState(StrEnum):
    UNOBSERVED = "unobserved"
    HELD = "held"
    RELEASED = "released"


def lease_state(record_path: Path, *, lease: str = COLLECTOR_LEASE) -> LeaseState:
    from molt.file_locks import _release_file_lock, _try_acquire_file_lock

    path = record_path.parent / lease
    if not path.exists():
        return LeaseState.UNOBSERVED
    # Concurrent observers must not impersonate the exclusive collector.
    handle = _try_acquire_file_lock(path, create=False, shared=True)
    if handle is None:
        return LeaseState.HELD
    _release_file_lock(handle)
    return LeaseState.RELEASED


def stop_farm_service(
    host: cross_run.Host,
    transport: cross_run.SSHTransport,
    record: dict,
    *,
    admit_already_closed: bool = False,
) -> str:
    """Stop the exact systemd-owned cgroup, including descendants of an exited worker."""
    if host.os is not authorities().HostOS.LINUX:
        raise ValueError(f"{host.name}: cancellation has no owned OS service")
    stage = PurePosixPath(record["stage"])
    unit = farm_service(str(stage))
    owner = shlex.quote(str(stage / ".molt-owner"))
    expected = shlex.quote(record["nonce"])
    service = shlex.quote(unit)
    stage_word = shlex.quote(str(stage))
    closed = (
        f'if test "$(systemctl --user show --property=LoadState --value -- {service})" = not-found &&\n'
        f'   test "$(systemctl --user show --property=ActiveState --value -- {service})" = inactive; then exit 0; fi\n'
        if admit_already_closed
        else ""
    )
    transport.shell_command(
        f"set -eu\n"
        f"test ! -L {stage_word}\n"
        f"test ! -L {owner}\n"
        f'test "$(cat {owner})" = {expected}\n'
        f"{user_service_environment()}"
        f"{closed}"
        f'test "$(systemctl --user show --property=Description --value -- {service})" = {service}\n'
        f"systemctl --user stop -- {service}\n",
        timeout=CANCEL_GRACE_S + 120,
    )
    return unit


def cancel(record_path: Path, *, reason: str) -> RunState | None:
    """Close a run, or leave a cancellation request for its attached collector."""
    from molt.file_locks import _release_file_lock, _try_acquire_file_lock

    handle = _try_acquire_file_lock(record_path.parent / COLLECTOR_LEASE)
    if handle is not None:
        try:
            return _cancel_leased(record_path, reason=reason)
        finally:
            _release_file_lock(handle)
    record = read_run(record_path)
    state = record["state"]
    if state in CLOSED_WORKER_STATES:
        return state
    if state is not RunState.LAUNCHED:
        raise InvalidRunTransition(f"{record_path}: cannot cancel a run in {state}")
    host = record_host(record)
    if host.os is not authorities().HostOS.LINUX:
        raise ValueError(f"{host.name}: cancellation has no owned OS service")
    write_json(record_path.with_name(CANCEL_REQUEST), reason)
    # The collector may have exited between the failed acquisition and publication.
    handle = _try_acquire_file_lock(record_path.parent / COLLECTOR_LEASE)
    if handle is not None:
        try:
            return _cancel_leased(record_path, reason=reason)
        finally:
            _release_file_lock(handle)
    print(f"trunk-loop: cancellation requested for {record_path}", flush=True)
    return None


def _requested_cancellation(record_path: Path) -> str | None:
    from molt.exact_json import read_exact

    path = record_path.with_name(CANCEL_REQUEST)
    try:
        path.lstat()
    except FileNotFoundError:
        return None
    reason = read_exact(path, max_bytes=1024 * 1024, label="cancellation request")
    if not isinstance(reason, str):
        raise ValueError(f"{path}: cancellation request needs a reason")
    return reason


def _stop_leased(
    record_path: Path,
    record: dict,
    host: cross_run.Host,
    transport: cross_run.SSHTransport,
    reason: str,
) -> None:
    unit = stop_farm_service(host, transport, record, admit_already_closed=True)
    _record_cancelled(record_path, record, reason=reason, stopped=unit)
    if "landing" not in record:
        retire_remote_run(record_path, record)


def _cancel_leased(record_path: Path, *, reason: str) -> RunState:
    record = read_run(record_path)
    state = record["state"]
    if state in CLOSED_WORKER_STATES:
        return state
    if state is not RunState.LAUNCHED:
        raise InvalidRunTransition(
            f"{record['run_id']}: only a launched run is cancelled ({state})"
        )
    host, transport = transfer_for_record(record)
    requested = _requested_cancellation(record_path)
    if requested is not None:
        _stop_leased(record_path, record, host, transport, requested)
        return RunState.CANCELLED
    try:
        _, terminal = observe(host, transport, None)
    except json.JSONDecodeError:
        _stop_leased(record_path, record, host, transport, reason)
        return RunState.CANCELLED
    refused = None
    if terminal is not None:
        try:
            _collect_live(record_path, record)
            return read_run(record_path)["state"]
        except ResultRefused as exc:
            # The caller abandons this run, and its worker is done: a refused
            # result still closes the run, or every later start collects it.
            refused = failure_text(exc)
        except (ResultArchiveUnusable, json.JSONDecodeError):
            _stop_leased(record_path, record, host, transport, reason)
            return RunState.CANCELLED
    if refused is None:
        _stop_leased(record_path, record, host, transport, reason)
        return RunState.CANCELLED
    _record_cancelled(record_path, record, reason=reason, stopped=None, refused=refused)
    if "landing" not in record:
        retire_remote_run(record_path, record)
    return RunState.CANCELLED


def _record_cancelled(
    record_path: Path,
    record: dict,
    *,
    reason: str,
    stopped: str | None,
    refused: str | None = None,
) -> None:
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
    _write_run_record(record_path, record)
    print(
        f"trunk-loop: cancelled {record['run_id']}: {reason}; {stopped}"
        + (f"; result refused: {refused}" if refused else ""),
        flush=True,
    )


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
# A round of a waiting collector is one observation and, when a cancellation
# was requested, the stop, log pull and retirement of the run. An observation
# and a stop take about 1,130 s at worst (a WSL host, every retry failing just
# before its timeout); a cell run that also pulls its log and retires could
# reach about 3,180 s on that same improbable path. A round that outlasts the
# limit is taken as stuck below Python (2026-12-24: directory system
# calls of six collectors never returned), and no thread can interrupt it. The
# process ends instead: the OS frees its leases, so `cancel` and a later
# `collect` act on the run again (HF-1456).
STALLED_ROUND_S = 1800
# After the limit the stacks go to descriptor 2. A reader that stopped reading
# must not keep the process alive, so the exit does not wait for that write.
STALLED_EXIT_GRACE_S = 5
_ROUND_DEADLINES: dict[object, float] = {}
_ROUND_CHANGED = threading.Condition()
_ROUND_WATCH: list[threading.Thread] = []


def _end_stalled_process() -> NoReturn:
    try:
        threading.Timer(STALLED_EXIT_GRACE_S, os._exit, args=(1,)).start()
        # `os.write` releases the interpreter while it blocks, so the timer
        # above still ends the process when nobody reads descriptor 2.
        names = {thread.ident: thread.name for thread in threading.enumerate()}
        text = ["trunk-loop: a collector round outlasted its limit\n"]
        for ident, frame in sys._current_frames().items():
            text.append(f"Thread {names.get(ident, ident)}:\n")
            text.extend(traceback.format_stack(frame))
        os.write(2, "".join(text).encode("utf-8", "replace"))
    finally:
        os._exit(1)


def _watch_round_deadlines() -> None:
    """Sleep until the earliest open deadline; a blocked system call holds no
    interpreter lock, so this thread runs while a collector is stuck in one."""
    with _ROUND_CHANGED:
        while True:
            if not _ROUND_DEADLINES:
                _ROUND_CHANGED.wait()
                continue
            remaining = min(_ROUND_DEADLINES.values()) - time.monotonic()
            if remaining <= 0:
                _end_stalled_process()
            _ROUND_CHANGED.wait(remaining)


@contextlib.contextmanager
def round_deadline(limit_s: float = STALLED_ROUND_S) -> Iterator[Callable[[], None]]:
    """End the process when one collector round outlasts `limit_s`.

    The caller starts each round with the yielded function. Collectors of one
    process run in threads; each holds its own deadline and the one watcher
    follows the earliest.
    """
    key = object()

    def start_round() -> None:
        with _ROUND_CHANGED:
            if not _ROUND_WATCH:
                watch = threading.Thread(
                    target=_watch_round_deadlines,
                    name="collector-round-deadline",
                    daemon=True,
                )
                watch.start()
                _ROUND_WATCH.append(watch)
            _ROUND_DEADLINES[key] = time.monotonic() + limit_s
            _ROUND_CHANGED.notify_all()

    try:
        start_round()
        yield start_round
    finally:
        with _ROUND_CHANGED:
            _ROUND_DEADLINES.pop(key, None)
            _ROUND_CHANGED.notify_all()


def lima_launch_lock(stage: str) -> str:
    owner = shlex.quote(str(PurePosixPath(stage) / ".molt-owner"))
    return f"test ! -L {owner}\nexec 9<{owner}\nflock -x 9\n"


class FarmObservation(NamedTuple):
    """One read of a farm service: whether it lives, how it ended, what it does."""

    alive: bool
    terminal: dict | None
    phase: PhaseObservation | None


def observe_farm_service(
    transport: cross_run.SSHTransport,
    stage: str,
    *,
    wait_s: int,
    fence_nonce: str | None = None,
    known: PhaseObservation | None = None,
) -> FarmObservation:
    """Read the Linux cgroup's lifetime, the run's phase and the terminal
    receipt in one trip. The wait ends early when the phase is not ``known``."""
    unit = shlex.quote(farm_service(stage))
    phase = shlex.quote(str(PurePosixPath(stage) / PHASE_RECORD))
    seen = shlex.quote(known.text if known is not None else "")
    marker = shlex.quote(transport.remote_path(TERMINAL_RECORD))
    fence, close = "", ""
    if fence_nonce is not None:
        identity = shlex.quote(str(PurePosixPath(stage) / "worker.identity"))
        fence = (
            lima_launch_lock(stage)
            + f'test "$(cat <&9)" = {shlex.quote(fence_nonce)}\n'
            + f"test ! -L {identity}\n"
        )
        # A delayed launcher checks for an identity while holding this lock.
        close = (
            f"test -s {identity} || "
            f"printf '%s\\n' '{{\"ReturnValue\":1,\"ProcessId\":0}}' > {identity}\n"
        )
    reply = transport.shell_command(
        f"""set -eu
{user_service_environment()}{fence}waited=0
while :; do
 state=$(systemctl --user show --property=ActiveState --value -- {unit})
 case "$state" in
  inactive|failed)
   {close}
   if test -f {marker}; then
     printf '%s\\n' terminal
     cat {marker}
     exit 0
   fi
   break;;
  activating|active|deactivating|reloading|refreshing|maintenance) ;;
  *) echo "unknown farm service state: $state" >&2; exit 1;;
 esac
 if test "$waited" -ge {int(wait_s)}; then break; fi
 if test "$(cat {phase} 2>/dev/null || :)" != {seen}; then break; fi
 sleep 1
 waited=$((waited+1))
done
printf '%s\\n' "$state"
cat {phase} 2>/dev/null || :
""",
        timeout=60 + wait_s,
    )
    state, _, body = reply.partition("\n")
    if state == "terminal":
        return FarmObservation(False, json.loads(body), known)
    if state in {"inactive", "failed"}:
        return FarmObservation(False, None, known)
    if state in {
        "activating",
        "active",
        "deactivating",
        "reloading",
        "refreshing",
        "maintenance",
    }:
        text = body.strip()
        return FarmObservation(
            True, None, PhaseObservation.decode(text) if text else known
        )
    raise ValueError(f"farm service observation omitted its state: {state!r}")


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
        probe = f"{macos_probe()}molt_probe {pid}" if worker else "echo null"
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
    *,
    closed_service: str | None = None,
) -> NoReturn:
    """Record the evidence and fail at once; never wait on a vanished worker."""
    if closed_service is not None:
        reason = f"service {closed_service} exited"
    elif launched is None or launched.identity is None:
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
    _write_run_record(record_path, record)
    raise WorkerVanished(
        f"worker {pid} on {host.name} is gone with no terminal receipt: {reason}; "
        f"remote stage {record['stage']} retained; worker log {retained}"
    )


# A cell's results may nest: a landing writes per-gate logs beside its receipt.
# Every run kind shares one
# bound; a member must stay inside a selected cell's directory.
MAX_RESULT_MEMBER_DEPTH = 16
MAX_RESULT_MEMBER_BYTES = 512 * 1024 * 1024


class ResultArchive(StrEnum):
    ZIP = "results.zip"
    ZSTD = "results.zip.zst"


@contextlib.contextmanager
def _result_zip(path: Path, mode: Literal["r", "x"]) -> Generator[zipfile.ZipFile]:
    from molt.disk_capacity import require_storage_capacity
    from molt.storage_settings import HOST_STORAGE
    from molt.temporary_artifacts import OwnedTemporaryDirectory

    if path.name == ResultArchive.ZIP:
        with zipfile.ZipFile(path, mode, compression=zipfile.ZIP_DEFLATED) as archive:
            yield archive
        return
    with OwnedTemporaryDirectory(dir=path.parent) as temporary:
        raw = Path(temporary) / ResultArchive.ZIP
        if mode == "r":
            size = re.search(
                r"(?m)^Decompressed Size: .* \((\d+) B\)$",
                checked(["zstd", "-lv", str(path)]),
            )
            if size is None:
                raise ResultRefused("Zstandard archive omits its decompressed size")
            # The temporary stored ZIP and its extracted members coexist.
            expanded = 2 * int(size[1])
            usage = disk_usage(path.parent)
            if (
                usage.free - expanded
                < usage.total * HOST_STORAGE.standing_free_fraction
            ):
                raise OSError(
                    "Zstandard restore would cross the evidence volume's free-space floor"
                )
            require_storage_capacity(
                (path.parent,), kind="integration-receipts", additional_bytes=expanded
            )
            checked(["zstd", "-qd", "--long", str(path), "-o", str(raw)])
        with zipfile.ZipFile(raw, mode, compression=zipfile.ZIP_STORED) as archive:
            yield archive
        if mode == "x":
            checked(["zstd", "-q", "-3", "--long", str(raw), "-o", str(path)])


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
    limit: RunLimit = RunLimit(),
) -> int:
    record = read_run(record_path)
    if not RUN_TRANSITIONS[record["state"]]:
        _release_lima_reservation(record_path, record)
    if record["state"] is RunState.COLLECTED and "landing" in record:
        # Landing replay only reads the durable local archive.
        return _recorded_collection(record_path, record, inventory=inventory)
    # A poll can collect a finished result or act on a cancellation, so it
    # needs the same ownership as a waiting collector.
    with collector_lease(record_path):
        record = read_run(record_path)
        match record["state"]:
            case RunState.COLLECTED:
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
                return _collect_live(
                    record_path,
                    record,
                    wait=wait,
                    inventory=inventory,
                    limit=limit,
                )


def _collect_live(
    record_path: Path,
    record: dict,
    *,
    wait: bool = False,
    inventory: tuple[cross_run.Host, ...] | None = None,
    limit: RunLimit = RunLimit(),
) -> int:
    host, transport = transfer_for_record(record)
    launched = (
        ProcessProbe(**record["worker"]) if record.get("worker") is not None else None
    )
    linux = host.os is authorities().HostOS.LINUX
    fence_nonce = (
        record["nonce"]
        if linux
        and record.get("lima_backing_device") is not None
        and "launcher_pid" not in record
        and "launch_attempted_at" in record
        else None
    )
    blind_since: float | None = None
    phase: PhaseObservation | None = None

    def check_cancellation() -> None:
        if not record_path.is_file():
            raise WorkerVanished(
                f"{record['run_id']} on {host.name}: run record disappeared: {record_path}"
            )
        if (reason := _requested_cancellation(record_path)) is not None:
            _stop_leased(record_path, record, host, transport, reason)
            raise RunCancelled(reason)

    with round_deadline() as start_round:
        while True:
            start_round()
            check_cancellation()
            if limit.stopped():
                raise RunSuperseded(
                    f"controller stopped {record['run_id']} at {record['commit']}"
                )
            try:
                wait_s = int(limit.remaining(REMOTE_WAIT_S)) if wait else 0
                if linux:
                    alive, terminal, seen = observe_farm_service(
                        transport,
                        record["stage"],
                        wait_s=wait_s,
                        fence_nonce=fence_nonce,
                        known=phase,
                    )
                    if seen is not None and seen != phase:
                        phase = seen
                        limit.report(phase.phase, phase.holder)
                        limit.keep_place(transport, phase.phase, record)
                        print(
                            f"trunk-loop: {farm_service(record['stage'])} "
                            f"{phase.phase}"
                            + (f" for {phase.holder}" if phase.holder else ""),
                            flush=True,
                        )
                    current = None
                else:
                    current, terminal = observe(
                        host, transport, launched, wait_s=wait_s
                    )
                    alive = (
                        launched is not None
                        and launched.identity is not None
                        and current is not None
                        and current.identity == launched.identity
                    )
                    # Only a Linux stage is read for its phase. Elsewhere a
                    # live worker counts as admitted, never as a wait.
                    limit.report(TryPhase.ADMITTED)
            except (authorities().HostUnreachable, subprocess.TimeoutExpired) as exc:
                # An observation only reads, and the run is detached: a failed
                # round trip says nothing about it (2026-12-08: one dropped SSH
                # read cancelled a landing 18 minutes into its gates).
                blind_since = time.monotonic() if blind_since is None else blind_since
                if not wait or time.monotonic() - blind_since > UNREACHABLE_LIMIT_S:
                    raise
                print(
                    f"trunk-loop: {record['run_id']} host {host.name} unreachable "
                    f"({failure_text(exc)[:200]}); the run continues there",
                    flush=True,
                )
                time.sleep(limit.remaining(UNREACHABLE_POLL_S))
                continue
            blind_since = None
            check_cancellation()
            if terminal is not None:
                break
            if "launcher_pid" not in record and fence_nonce is None:
                raise RuntimeError(
                    f"{record['run_id']}: launch was never acknowledged, so no worker "
                    f"identity exists and no terminal receipt was published; remote "
                    f"stage {record['stage']} retained"
                )
            if not alive:
                worker_vanished(
                    record_path,
                    record,
                    host,
                    transport,
                    launched,
                    current,
                    closed_service=farm_service(record["stage"]) if linux else None,
                )
            if not wait:
                print("trunk-loop: completion unknown; retain stage and collect later")
                return 3
            owner = farm_service(record["stage"]) if linux else record["launcher_pid"]
            print(
                f"trunk-loop: {record['run_id']} on {host.name} worker {owner} alive; "
                "waiting for terminal receipt",
                flush=True,
            )
    if fence_nonce is not None and not alive:
        # The inactive guest is fenced before reading the terminal record.
        # Corrupt or foreign evidence cannot restart its writes.
        _release_lima_reservation(record_path, record)
    status = _retain_terminal_archive(
        transport,
        record_path,
        record,
        terminal,
        linux=linux,
    )
    check_cancellation()
    root = record_path.parents[2]
    transition(record, RunState.COLLECTED, terminal=terminal)
    _write_run_record(record_path, record)
    if "landing" not in record:
        retire_remote_run(record_path, record, inventory=inventory)
    print(f"trunk-loop: collected {root}; status={status}", flush=True)
    return 0 if status is TerminalStatus.SUCCESS else 1


@contextlib.contextmanager
def archive_restore_lease(root: Path) -> Generator[None]:
    from molt.file_locks import _acquire_file_lock, _release_file_lock, lock_wait_s

    lock = root.parents[1] / "archive-restore.lock"
    handle = _acquire_file_lock(
        lock, timeout_s=lock_wait_s(), timeout_message=f"archive restore: {lock}"
    )
    try:
        yield
    finally:
        _release_file_lock(handle)


def _retain_terminal_archive(
    transport: cross_run.SSHTransport,
    record_path: Path,
    record: dict,
    terminal: dict,
    *,
    linux: bool,
) -> TerminalStatus:
    from molt.disk_capacity import require_storage_capacity

    if (
        not isinstance(terminal, dict)
        or terminal.get("commit") != record["commit"]
        or terminal.get("run_id") != record["run_id"]
    ):
        raise ResultRefused("terminal result does not bind this run")
    archive_sha256 = terminal.get("archive_sha256")
    if not isinstance(archive_sha256, str):
        raise ResultRefused("terminal result has no archive digest")
    archive_name = terminal.get("archive", ResultArchive.ZIP)
    if archive_name not in ResultArchive:
        raise ResultRefused("terminal result has an unknown archive format")
    name = ResultArchive(archive_name)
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
    # Download and expansion spend headroom on the same evidence volume.
    with archive_restore_lease(root):
        destination = record_path.parent / name
        if destination.exists():
            if digest(destination) != archive_sha256:
                # Retained: nothing re-pulls it while it exists.
                raise ResultRefused(
                    "retained result archive differs from terminal identity"
                )
        else:
            partial = destination.with_name(destination.name + ".partial")

            @contextlib.contextmanager
            def remote_transfer() -> Generator[None]:
                try:
                    yield
                except (OSError, RuntimeError, subprocess.SubprocessError) as exc:
                    if linux:
                        archive = shlex.quote(transport.remote_path(name))
                        if (
                            transport.shell_command(
                                f"if test -f {archive}; then echo present; else echo missing; fi"
                            )
                            == "missing"
                        ):
                            raise ResultArchiveUnusable(
                                f"{record['run_id']}: terminal.json survived but {name} is missing"
                            ) from exc
                    raise

            size = terminal.get("archive_bytes")
            if size is None:
                with remote_transfer():
                    size = transport.stage_file_size(name)
            if type(size) is not int or size <= 0:
                raise ResultRefused("terminal result has an invalid archive size")
            # A local capacity refusal says nothing about remote custody.
            require_storage_capacity(
                (destination.parent,),
                kind="integration-receipts",
                additional_bytes=size,
            )
            with remote_transfer():
                transport.pull(name, partial)
            if partial.stat().st_size != size or digest(partial) != archive_sha256:
                raise ResultArchiveUnusable(
                    "collected result archive digest mismatch; retain partial transfer"
                )
            from molt.file_publication import durable_publish_exclusive

            durable_publish_exclusive(partial, destination)
        try:
            _admit_verified_archive(destination, record, terminal, root)
        except ResultRefused:
            raise
        except (ValueError, KeyError, zipfile.BadZipFile) as exc:
            # The archive passed its digest: a retry reads the same bytes.
            raise ResultRefused(f"verified result archive refused: {exc}") from exc
    return status


def _admit_verified_archive(
    destination: Path, record: dict, terminal: dict, root: Path
) -> None:
    """Check each cell's receipt in the digest-verified archive, then extract
    its members under the run's evidence directories."""
    with _result_zip(destination, "r") as archive:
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
        if destination.name == ResultArchive.ZIP:
            from molt.disk_capacity import require_storage_capacity

            require_storage_capacity(
                (destination.parent,),
                kind="integration-receipts",
                additional_bytes=sum(item.file_size for item in archive.infolist()),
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


def verified_collected_archive(record_path: Path, terminal: dict) -> Path:
    """Bind retained bytes to the terminal digest before reading evidence."""
    archive = record_path.parent / ResultArchive(
        terminal.get("archive", ResultArchive.ZIP)
    )
    if not archive.is_file() or digest(archive) != terminal["archive_sha256"]:
        raise ValueError(
            f"{record_path.parent.name}: collected run lost or changed its retained archive"
        )
    return archive


def _recorded_collection(
    record_path: Path,
    record: dict,
    *,
    inventory: tuple[cross_run.Host, ...] | None = None,
) -> int:
    """Re-read a collected run from its retained, digest-checked archive."""
    terminal = record["terminal"]
    verified_collected_archive(record_path, terminal)
    status = TerminalStatus(terminal["status"])
    print(
        f"trunk-loop: {record['run_id']} already collected; status={status}", flush=True
    )
    if "landing" not in record:
        retire_remote_run(record_path, record, inventory=inventory)
    return 0 if status is TerminalStatus.SUCCESS else 1


class RemoteRetirement(StrEnum):
    """What retirement did with a terminal run's remote allocations.

    Retirement is orthogonal to the run lifecycle: a COLLECTED, VANISHED,
    ABANDONED or CANCELLED run is retired afterwards and never re-enters
    RunState.
    """

    RETIRED = "retired"  # stage, worktrees and proof roots removed
    DEFERRED = "deferred"  # the run may still use its allocations
    FAILED = "failed"  # an allocation refused removal; retried by explicit recovery


_TERMINAL_RUN_STATES: Final = CLOSED_WORKER_STATES | {RunState.ABANDONED}
_RETIREMENT_TIMEOUT_S: Final = 300.0


def retire_remote_run(
    record_path: Path,
    record: dict,
    *,
    inventory: tuple[cross_run.Host, ...] | None = None,
) -> RemoteRetirement:
    """Remove a terminal run's remote stage, worktrees and proof roots.

    The local record and evidence are complete before this runs; a failure is
    recorded and retried by explicit recovery, never raised into a landing.
    Allocation paths must match the owned allocation rule and the request's
    admitted host. A standalone recovery without that snapshot validates its
    destructive retirement against the current local inventory.
    """
    if record["state"] not in _TERMINAL_RUN_STATES:
        raise InvalidRunTransition(
            f"{record['run_id']}: only a terminal run retires its allocations"
        )
    previous = record.get("remote_retirement") or {}
    if previous.get("status") == RemoteRetirement.RETIRED:
        _open_run_marker(record_path).unlink(missing_ok=True)
        return RemoteRetirement.RETIRED
    try:
        status, detail = _retire_allocations(record_path, record, inventory=inventory)
    except (OSError, RuntimeError, ValueError, subprocess.SubprocessError) as exc:
        status, detail = RemoteRetirement.FAILED, failure_text(exc)
    record["remote_retirement"] = {
        "status": status,
        "observed_at": datetime.now(UTC).isoformat(),
        "detail": detail,
    }
    write_json(record_path, record)
    if status is RemoteRetirement.RETIRED:
        _open_run_marker(record_path).unlink(missing_ok=True)
    else:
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
    # Retirement acts on the inventory's host. The record's host snapshot
    # need only name it and agree on custody paths; its other fields (such
    # as a gate purpose since retired) say nothing about what to remove.
    snapshot = record.get("host")
    if (
        not isinstance(snapshot, dict)
        or not {"name", "os", "custody_root", "checkout", "remote_dir"}
        <= snapshot.keys()
    ):
        return RemoteRetirement.FAILED, "missing host custody snapshot"
    hosts = (
        authorities().parse_inventory(_REPO_ROOT / "tools/cross_hosts.toml")
        if inventory is None
        else inventory
    )
    host = next((item for item in hosts if item.name == snapshot["name"]), None)
    if host is None or (
        host.os.value,
        host.custody_root,
        host.checkout,
        host.remote_dir,
    ) != (
        snapshot["os"],
        snapshot["custody_root"],
        snapshot["checkout"],
        snapshot["remote_dir"],
    ):
        raise ValueError(
            f"{snapshot['name']}: the run record's custody paths differ from the inventory"
        )
    host, transport = transfer_for_host(record, host)
    for path in (record["stage"], record["checkout"], record["controller"]):
        parts = (PureWindowsPath if host.is_windows else PurePosixPath)(path).parts
        if ".." in parts:
            raise ValueError(f"run allocation path is not normalized: {path}")
    allocations = [
        (record["checkout"], record["commit"]),
        (record["controller"], record["controller_commit"]),
    ]
    never_launched = (
        record["state"] is RunState.ABANDONED and "launch_attempted_at" not in record
    )
    if not never_launched and host.os is not authorities().HostOS.LINUX:
        return RemoteRetirement.DEFERRED, "host has no inherited farm slot lock"
    log = record_path.parent / "worker.log"
    if not log.exists():
        with contextlib.suppress(
            OSError, RuntimeError, ValueError, subprocess.SubprocessError
        ):
            transport.pull("worker.log", log)
    script = worktree_retirement_script(host, allocations)
    if not never_launched:
        script = slot_retirement_script(
            record, allocations, slot_retirement(host, record["stage"]) + "\n" + script
        )
        result = transport.shell_command(
            script + transport.cleanup_script() + "\nprintf '%s\\n' retired\n",
            timeout=_RETIREMENT_TIMEOUT_S,
        )
        match result.splitlines()[-1:]:
            case ["busy"]:
                return RemoteRetirement.DEFERRED, "the run's slot is still held"
            case ["retired"]:
                return RemoteRetirement.RETIRED, "stage and worktrees removed"
            case _:
                raise ValueError("farm retirement omitted the slot lock verdict")
    if host.is_windows:
        transport.windows_command(script, timeout=_RETIREMENT_TIMEOUT_S)
    else:
        transport.shell_command(script, timeout=_RETIREMENT_TIMEOUT_S)
    transport.cleanup()
    return RemoteRetirement.RETIRED, "stage and worktrees removed"


def slot_retirement_script(
    record: dict,
    allocations: list[tuple[str, str]],
    script: str,
) -> str:
    """Retire a launched run once its own service has stopped.

    The run's worker slot lock lives in its service's file-descriptor store
    (``retain_linux_slot``), which the service does not preserve past its
    stop. So the run holds a slot exactly while its service is not inactive
    or failed. The shared slot lock cannot say which run holds it, and a
    run that died before taking one has no slot file to read.
    """
    stage = PurePosixPath(record["stage"])
    stage_word = shlex.quote(str(stage))
    owner = shlex.quote(str(stage / ".molt-owner"))
    unit = shlex.quote(farm_service(record["stage"]))
    check_absent = " && ".join(
        f"test ! -e {shlex.quote(path)} && test ! -L {shlex.quote(path)}"
        for path, _ in allocations
    )
    authority = f"""{user_service_environment()}state=$(systemctl --user show --property=ActiveState --value -- {unit})
case "$state" in
 inactive|failed) ;;
 activating|active|deactivating|reloading|refreshing|maintenance)
  printf '%s\\n' busy
  exit 0;;
 *) echo "unknown farm service state: $state" >&2; exit 1;;
esac"""
    return f"""set -eu
if test ! -e {stage_word} && test ! -L {stage_word}; then
  if ! ( {check_absent} ); then
    echo 'farm stage missing while its worktrees remain; retained' >&2
    exit 1
  fi
  printf '%s\\n' retired
  exit 0
fi
test ! -L {stage_word}
test ! -L {owner}
test "$(cat {owner})" = {shlex.quote(record["nonce"])}
{authority}
{script}"""


def worktree_retirement_script(host, allocations: list[tuple[str, str]]) -> str:
    """A detached gate may check out another revision before cancellation.

    Bind to the registered path and birth of its private HEAD reflog.
    Never remove an attached branch or an unrelated registration.
    """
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
            "  elseif ($line -eq 'detached' -and $tree -ieq $path) {\n"
            "   $birth=git -C $path reflog show --format=%H HEAD | Select-Object -Last 1\n"
            "   if (!$LASTEXITCODE -and $birth -ceq $head) { $found=$true }\n"
            "  }\n"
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
            'if printf \'%s\\n\' "$listing" | awk -v p="$path" '
            '\'$1=="worktree" {w=substr($0, 10)} $1=="detached" && w==p {f=1} END {exit !f}\' &&\n'
            '   test ! -L "$path" &&\n'
            '   test "$(git -C "$path" reflog show --format=%H HEAD | tail -1)" = "$head"; then\n'
            ' git -C "$repo" worktree remove --force "$path"\n'
            'elif [ -e "$path" ] || [ -L "$path" ]; then\n'
            ' echo "$path is not this run\'s registered worktree at $head; retained" >&2; exit 3\n'
            "fi"
        )
    return under_registry_lock(host, "\n".join(lines)) + "\n"


def retire_terminal_runs(
    host_name: str,
    *,
    repo: Path = _REPO_ROOT,
    inventory: tuple[cross_run.Host, ...] | None = None,
    now: datetime | None = None,
) -> dict[str, RemoteRetirement]:
    """The owned retry: retire every open terminal run of ``host_name``.

    Only explicit host recovery reads OPEN_RUNS. Leave live owners alone.
    Collect launched orphans past their service deadline and abandon a
    never-launched preparation only after its starter lease has closed.
    """
    from molt.dx import artifact_root

    outcomes = {}
    now = now or datetime.now(UTC)
    trunk = artifact_root(repo) / "evidence" / "trunk-loop"
    for marker in sorted((trunk / OPEN_RUNS / host_name).glob("*")):
        record_path = trunk / marker.read_text(encoding="utf-8")
        try:
            record = read_run(record_path)
        except FileNotFoundError:
            print(
                f"trunk-loop: open run {marker.name} has no record; "
                "its host allocations cannot be retired from here",
                file=sys.stderr,
            )
            continue
        if record.get("schema") != SCHEMA:
            continue
        state = record["state"]
        ownership = LeaseState.UNOBSERVED
        if state in {RunState.LAUNCHED, RunState.PREPARING}:
            lease = COLLECTOR_LEASE if state is RunState.LAUNCHED else STARTER_LEASE
            try:
                ownership = lease_state(record_path, lease=lease)
            except OSError as exc:
                # A lease that cannot be probed (no flock on the volume) is
                # unknown: leave the run open.
                print(
                    f"trunk-loop: {record_path}: cannot probe {lease} ({exc}); "
                    "left open",
                    file=sys.stderr,
                )
                continue
        if state is RunState.LAUNCHED:
            launched = datetime.fromisoformat(record["launch_attempted_at"])
            ended = now > launched + ORPHANED_RUN_AGE
            try:
                if ownership is not LeaseState.HELD and ended:
                    collect(record_path, wait=False)
            except (WorkerVanished, OSError, RuntimeError, ValueError) as exc:
                print(
                    f"trunk-loop: orphaned {record['run_id']}: {exc}", file=sys.stderr
                )
            record = read_run(record_path)
        elif state is RunState.PREPARING and ownership is LeaseState.RELEASED:
            record = _after_starter(record_path, now)
        terminal = record["state"] in _TERMINAL_RUN_STATES
        retired = (record.get("remote_retirement") or {}).get("status")
        if terminal:
            _release_lima_reservation(record_path, record)
        if terminal and retired != RemoteRetirement.RETIRED:
            try:
                outcomes[record["run_id"]] = retire_record(
                    record_path, inventory=inventory
                )
            except RuntimeError as exc:
                print(f"trunk-loop: {record_path}: {exc}", file=sys.stderr)
    return outcomes


def retire_record(
    record_path: Path, *, inventory: tuple[cross_run.Host, ...] | None = None
) -> RemoteRetirement:
    with collector_lease(record_path):
        record = read_run(record_path)
        return retire_remote_run(record_path, record, inventory=inventory)


def start_retirement(record_path: Path, *, inventory_path: Path) -> None:
    """Arm the existing detached supervisor before a worker can start."""
    from tools.detached_execution import launch_detached, python_command

    launch_detached(
        record_path.parent / "retirement",
        python_command(
            str(Path(__file__).resolve()),
            "retire",
            "--after-collector",
            "--record",
            str(record_path),
            "--inventory",
            str(inventory_path),
        ),
        cwd=record_path.parent,
        environment=os.environ,
    )


def _after_starter(record_path: Path, now: datetime) -> dict:
    """Read the starter's last word once its OS lease has closed."""
    record = read_run(record_path)
    if record["state"] is RunState.PREPARING and "launch_attempted_at" not in record:
        transition(
            record,
            RunState.ABANDONED,
            abandoned={
                "observed_at": now.isoformat(),
                "error": "its starter exited before any launch",
            },
        )
        _write_run_record(record_path, record)
    return record


def finish_collection(
    record_path: Path, inventory: tuple[cross_run.Host, ...] | None
) -> None:
    """Wait for the initiating process to release custody, then finish its work."""
    from molt.file_locks import wait_for_writer_exit

    wait_for_writer_exit(record_path.parent / STARTER_LEASE)
    record = _after_starter(record_path, datetime.now(UTC))
    if record["state"] not in _TERMINAL_RUN_STATES:
        try:
            collect(record_path, inventory=inventory)
        except (RunCancelled, WorkerVanished) as exc:
            print(f"trunk-loop: {record_path}: {exc}", file=sys.stderr)
            if read_run(record_path)["state"] not in (
                RunState.CANCELLED,
                RunState.VANISHED,
            ):
                raise


def slot_cargo_target(custody_root: Path, slot: int) -> Path:
    """The resident target of a non-Linux worker's slot. A Linux run holding
    the slot retires it: Linux builds in the stage's own target.

    Cargo names a path package's artifacts by its path relative to the
    workspace root, so two run worktrees at different commits produce the same
    artifact names. Two concurrent workers sharing one target therefore
    overwrite each other's crates between a build and the link that uses it
    (2026-11-29: a run linked another commit's molt-codegen-abi and failed
    with E0432). A slot's index has its own root, so only the collector
    holding the slot can select it for retirement or adoption.
    """
    return custody_root / "target" / f".farm-slot-{slot}" / "target" / "cargo"


def worker_slot_locks(host: cross_run.Host) -> tuple[Path, ...]:
    """The host's slot locks for the currently admitted worker slots."""
    stage = Path(host.remote_dir)
    return tuple(
        stage / ("trunk-worker.lock" if slot == 0 else f"trunk-worker.{slot}.lock")
        for slot in range(host.max_workers)
    )


def lima_discard_argv(custody: str) -> list[str]:
    return [
        "/bin/sh",
        "-ec",
        'mount=$(findmnt --first-only --noheadings --output TARGET --target "$1")\n'
        'exec sudo -n fstrim --verbose -- "$mount"',
        "farm-discard",
        custody,
    ]


def discard_lima_free_blocks(custody: Path) -> None:
    process = _COMMANDS.start_owned(lima_discard_argv(str(custody)))
    status = _COMMANDS.wait_owned(process, timeout=_RETIREMENT_TIMEOUT_S)
    if status != 0:
        print(
            f"Lima guest discard failed for {custody}: exit {status}", file=sys.stderr
        )


def _empty_idle_compile_caches(
    host: cross_run.Host,
    custody: Path,
    env: Mapping[str, str],
    held_slot_fd: int | None,
    measure: Callable[[Path], int],
) -> int:
    """Owner rule (2026-12-10): near the floor with no build running, empty
    the kache store and the compile cache. Every other worker slot stays
    locked while they go, so no build starts against a half-removed cache.
    """
    from molt.custody_layout import storage_rule
    from molt.default_paths import _default_molt_cache, hot_path
    from molt.dx import configured_artifact_root
    from molt.file_locks import _release_file_lock, _try_acquire_file_lock
    from molt.file_publication import durable_remove_path

    assert host.checkout is not None
    checkout = Path(host.checkout)
    held = []
    try:
        for slot, lock in recorded_worker_slot_locks(Path(host.remote_dir)):
            if not lock.exists() or (
                held_slot_fd is not None
                and os.path.samestat(os.fstat(held_slot_fd), lock.lstat())
            ):
                continue
            if (handle := _try_acquire_file_lock(lock, create=False)) is None:
                print(f"{host.name}: compile caches kept: slot {slot} is building")
                return measure(custody)
            held.append(handle)
        artifact = configured_artifact_root(env, relative_to=checkout)
        caches = [_default_molt_cache(environ=env, cwd=checkout)]
        if artifact is not None:
            caches.append(hot_path(artifact, *storage_rule("kache").relative))
        for cache in caches:
            if cache.is_dir() and cache.stat().st_dev == custody.stat().st_dev:
                durable_remove_path(cache)
                print(f"{host.name}: emptied idle compile cache {cache}")
        return measure(custody)
    finally:
        for handle in held:
            _release_file_lock(handle)


def recorded_worker_slot_locks(stage: Path) -> Iterator[tuple[int, Path]]:
    """Discover occupied or ended slots from their persistent lock files."""
    yield 0, stage / "trunk-worker.lock"
    for path in stage.glob("trunk-worker.*.lock"):
        slot = path.name.removeprefix("trunk-worker.").removesuffix(".lock")
        with contextlib.suppress(FileNotFoundError):
            if re.fullmatch(r"[1-9][0-9]*", slot) and stat.S_ISREG(
                path.lstat().st_mode
            ):
                yield int(slot), path


def reclaim_farm_host_temp(host: cross_run.Host, custody: Path) -> bool:
    """Reclaim closed guard leases in this farm's host-temp namespaces."""
    from molt.dx import ARTIFACT_ROOT_ENV, SCRATCH_STORAGE_ENV, SHARED_MEMORY_ROOT
    from molt.temporary_artifacts import (
        ScratchRetention,
        reclaim_terminal_scratch,
        scratch_roots,
    )

    if host.checkout is None:
        return False
    checkout = Path(host.checkout)
    environment = {ARTIFACT_ROOT_ENV: str(custody)}
    roots: set[Path] = set()
    for base in (SHARED_MEMORY_ROOT, Path("/tmp")):
        if not base.is_dir():
            continue
        base = base.resolve()
        roots.update(
            root
            for root in scratch_roots(
                checkout, {**environment, SCRATCH_STORAGE_ENV: f"disk:{base}"}
            )
            if root.is_relative_to(base) and root.is_dir()
        )
    if not roots:
        return False
    from molt.memory_guard_paths import active_guard_marker_dir
    from molt.process_model import ProcessSnapshotError, sample_processes
    from tools.memory_guard_core.active_custody import (
        ActiveCustodyError,
        reconcile_active_guard_markers,
    )

    active = active_guard_marker_dir(checkout, environment)
    if active.is_dir():
        try:
            reconcile_active_guard_markers(active, sample_processes, apply=True)
        except (ActiveCustodyError, ProcessSnapshotError, OSError) as error:
            print(f"{host.name}: active scratch custody unavailable: {error}")
            return False
    reclaimed = False
    for root in sorted(roots):
        result = reclaim_terminal_scratch(
            root, retention=ScratchRetention(count=0, bytes=0)
        )
        if result["reclaimed"]:
            reclaimed = True
            print(f"{host.name}: reclaimed host-temp scratch at {root}")
        if errors := result["errors"]:
            print(f"{host.name}: host-temp scratch at {root}: {errors}")
    return reclaimed


def release_farm_run_scratch(checkout: Path, env: Mapping[str, str]) -> None:
    """Retire this checkout's scratch once its guarded commands have closed."""
    from molt.checkout_state import (
        CheckoutOwner,
        bound_checkout_owner,
        checkout_state_retirement,
    )
    from molt.dx import artifact_root, scratch_root
    from molt.file_publication import durable_remove_path, resolve_owned_path
    from tools.disk_guard import _guard_protection, assert_safe_to_delete

    root = artifact_root(checkout, env)
    path = scratch_root(checkout, env)
    with checkout_state_retirement(path) as exclusive:
        if (
            exclusive
            and path.is_dir()
            and resolve_owned_path(path) == path
            and path.stat().st_dev == root.stat().st_dev
            and bound_checkout_owner(path, root) == CheckoutOwner(checkout, "scratch")
            and not _guard_protection((root,)).protects(path, root)
        ):
            assert_safe_to_delete(path, root)
            durable_remove_path(
                path, retirement_scope="scratch", reclaim_existing=False
            )


def reclaim_farm_scratch(
    host: cross_run.Host,
    custody: Path,
    free: int,
    required_free_bytes: int,
    measure: Callable[[Path], int],
) -> int:
    """Retire recorded scratch whose nonce-owned source allocation is gone."""
    from molt.checkout_state import (
        LAST_USE_STAMP,
        PROTECTION_WINDOW_S,
        bound_checkout_owner,
        checkout_state_retirement,
        owner_is_absent,
    )
    from molt.custody_layout import disk_scratch_roots_of
    from molt.file_publication import (
        durable_remove_path,
        reclaim_retired_paths,
        resolve_owned_path,
    )
    from tools.disk_guard import _guard_protection, assert_safe_to_delete

    container, _ = disk_scratch_roots_of(custody)
    if (
        not container.is_dir()
        or container.is_symlink()
        or container.stat().st_dev != custody.stat().st_dev
    ):
        return free

    def skip(failed: Exception) -> None:
        print(f"farm reclaim: kept {failed}", file=sys.stderr, flush=True)

    if reclaim_retired_paths(
        container, retirement_scope="scratch", skip_failed_leaf=skip
    ):
        free = measure(custody)
        if free >= required_free_bytes:
            return free

    def last_use(path: Path) -> float | None:
        owner = bound_checkout_owner(path, custody)
        if owner is None or owner.kind != "scratch":
            return None
        nonce = owner.path.name.rsplit("-", 1)[-1]
        if re.fullmatch(r"[0-9a-f]{32}", nonce) is None:
            return None
        if str(owner.path) not in host_paths(host, nonce):
            return None
        # An extant source allocation can still have a detached reader.
        if not owner_is_absent(owner, custody):
            return None
        stamp = (path / LAST_USE_STAMP).lstat()
        if not stat.S_ISREG(stamp.st_mode):
            return None
        return stamp.st_mtime

    cutoff = time.time() - PROTECTION_WINDOW_S
    candidates: list[tuple[float, Path]] = []
    with os.scandir(container) as entries:
        for entry in entries:
            if not entry.is_dir(follow_symlinks=False):
                continue
            path = Path(entry.path)
            with contextlib.suppress(FileNotFoundError):
                used = last_use(path)
                if used is not None and used <= cutoff:
                    candidates.append((used, path))
    for used, path in sorted(candidates):
        if free >= required_free_bytes:
            break
        with checkout_state_retirement(path) as exclusive:
            if not exclusive:
                continue
            try:
                if (
                    resolve_owned_path(path) != path
                    or path.stat().st_dev != custody.stat().st_dev
                    or last_use(path) != used
                    or _guard_protection((custody,)).protects(path, custody)
                ):
                    continue
                assert_safe_to_delete(path, custody)
                durable_remove_path(
                    path, retirement_scope="scratch", reclaim_existing=False
                )
            except (OSError, ValueError) as error:
                print(f"{host.name}: scratch {path} retained: {error}")
                continue
        measured = measure(custody)
        if measured <= free:
            return measured
        free = measured
    return free


def collect_farm_targets(
    host: cross_run.Host,
    *,
    required_free_bytes: int,
    measure_free: Callable[[Path], int] | None = None,
    environ: Mapping[str, str] | None = None,
    held_slot_fd: int | None = None,
    proactive: bool = False,
    backing_deficit: bool = False,
) -> None:
    """Reclaim farm artifacts from their recorded last use on one host."""
    from molt.cache_eviction import reclaim_shortfall
    from molt.default_paths import _default_molt_cache
    from molt.disk_capacity import _default_measure_free_bytes
    from molt.file_locks import _release_file_lock, _try_acquire_file_lock
    from molt.file_publication import resolve_owned_path

    if host.os is not authorities().HostOS.LINUX:
        print(f"{host.name}: farm targets retained without an inherited slot lock")
        return
    if host.custody_root is None:
        raise ValueError(f"{host.name}: no admitted farm custody root")
    custody = resolve_owned_path(Path(host.custody_root))
    measure = _default_measure_free_bytes if measure_free is None else measure_free
    collector = _try_acquire_file_lock(Path(host.remote_dir) / "storage-collector.lock")
    if collector is None:
        print(f"{host.name}: collector already running")
        return
    try:
        before = measure(custody)
        free = (
            measure(custody)
            if not proactive and reclaim_farm_host_temp(host, custody)
            else before
        )
        env = os.environ if environ is None else environ
        if free < required_free_bytes and host.checkout is not None:
            cache = _default_molt_cache(environ=env, cwd=Path(host.checkout))
            if (
                cache.is_relative_to(custody)
                and cache.is_dir()
                and cache.stat().st_dev == custody.stat().st_dev
            ):
                free = reclaim_shortfall(
                    cache,
                    free_bytes=free,
                    required_free_bytes=required_free_bytes,
                    measure_free=measure,
                    environ=env,
                )
                if not proactive and free < required_free_bytes:
                    from molt.build_record import records_root, trim_if_due

                    with contextlib.suppress(FileNotFoundError, ValueError):
                        records = resolve_owned_path(records_root(cache))
                        if (
                            records.is_dir()
                            and records.stat().st_dev == custody.stat().st_dev
                        ):
                            trim_if_due(records)
                            free = measure(custody)
            if not proactive and free < required_free_bytes:
                from molt.uv_environment import retire_checkout_bytecode

                retired = retire_checkout_bytecode(
                    Path(host.checkout),
                    custody / "worktrees",
                    custody=custody,
                    environ=env,
                )
                if retired:
                    print(
                        f"{host.name}: retired bytecode of {len(retired)} removed worktree(s)"
                    )
                    free = measure(custody)
        if not proactive and free < required_free_bytes and host.checkout is not None:
            free = reclaim_farm_scratch(
                host, custody, free, required_free_bytes, measure
            )
            if free < required_free_bytes:
                free = _empty_idle_compile_caches(
                    host, custody, env, held_slot_fd, measure
                )
        after = measure(custody)
        print(f"{host.name}: free bytes before={before} after={after}")
        # Guest free blocks satisfy guest admission immediately. Returning
        # blocks to APFS is needed only for a measured backing deficit.
        if backing_deficit and host.lima_vm is not None and after > before:
            discard_lima_free_blocks(custody)
    finally:
        _release_file_lock(collector)


def worker_environment(record: dict) -> dict[str, str]:
    from molt.cargo_execution_policy import (
        RUST_COMPILER_CACHE_ENV,
        farm_compile_cache_environment,
    )
    from molt.dx import RunContext
    from molt.process_environment import ProcessEnvironment
    from tools.proof_command_argv import proof_child_environment

    # DX owns source/toolchain/artifact addresses. Do not inherit a service's
    # foreign virtualenv or cross-cell pytest arguments into the task.
    from molt.dx import CANONICAL_RUN_ENV_KEYS, DX_ENV_KEYS, SCRATCH_STORAGE_ENV

    baseline = dict(proof_child_environment(os.environ))
    for key in {
        *CANONICAL_RUN_ENV_KEYS,
        *DX_ENV_KEYS,
        "VIRTUAL_ENV",
        "UV_PROJECT_ENVIRONMENT",
        "MOLT_VENV",
        "PYTHONPATH",
        "TMP",
        "TEMP",
        "TMPDIR",
        SCRATCH_STORAGE_ENV,
    }:
        baseline.pop(key, None)
    baseline.update(
        PYTHONDONTWRITEBYTECODE="1", PYTHONUTF8="1", PYTHONIOENCODING="utf-8"
    )
    root = Path(record["host"]["custody_root"])
    # Linux builds share products through the artifact root.
    # Mutable outputs belong to the run, including failures and cancellation.
    # Other platforms retain their existing slot and retirement contract.
    baseline["CARGO_TARGET_DIR"] = str(Path(record["stage"]) / "target" / "cargo")
    baseline["MOLT_DIFF_CARGO_TARGET_DIR"] = baseline["CARGO_TARGET_DIR"]
    # Each run builds a different commit, so incremental state is rarely
    # reused; it held 2.7 GB of a 47 GB slot target (2026-12-08).
    baseline["CARGO_INCREMENTAL"] = "0"
    baseline["RUSTUP_AUTO_INSTALL"] = "0"
    # Farm gates run rustc directly (HF-1028). A kache daemon self-spawns
    # inside the first compiling gate and serves every gate of every run on
    # the host; the spawner's process-tree closure then kills it with other
    # gates' compiles in flight. Each run builds a fresh target from a new
    # commit, so the cache saved about 4 CPU-minutes a run (2026-12-14).
    baseline[RUST_COMPILER_CACHE_ENV] = "off"
    host = record_host(record)
    # The same PATH head as every farm shell (posix_path_head): the pinned uv,
    # because proof commands run `uv` by name, then rustup's Cargo, which a CIM
    # worker's registry PATH may lack (rustup installs with --no-modify-path).
    baseline["PATH"] = os.pathsep.join(
        (
            str(Path(host_uv(host)).parent),
            str(Path.home() / ".cargo" / "bin"),
            baseline.get("PATH", ""),
        )
    )
    env = dict(
        RunContext(Path(record["checkout"])).dx_env(ProcessEnvironment(baseline))
    )
    if host.os is authorities().HostOS.LINUX or host.wsl_disk_gb is not None:
        device_bytes = (
            disk_usage(root).total
            if host.wsl_disk_gb is None
            else host.wsl_disk_gb * 1024**3
        )
        env.update(farm_compile_cache_environment(device_bytes))
    # dx_env may project an unselected environment address. The existing
    # publisher must choose its immutable generation before venv_env binds it.
    env.pop("UV_PROJECT_ENVIRONMENT", None)
    # The stage is private to this run. Its existing retirement closes
    # all readers and removes it even after a failed proof.
    env["MOLT_RUN_WORKSPACE"] = str(Path(record["stage"]) / "workspace")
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


def require_worker_capacity(
    host: cross_run.Host,
    checkout: Path,
    stage: Path,
    target: Path,
    env: Mapping[str, str],
    *,
    held_slot_fd: int | None = None,
    builds: bool = True,
    build_bytes: int | None = None,
) -> BatchReservation:
    """The run's build capacity: its stage, checkout and toolchain volumes.

    Admit once after the worker takes its slot and before provisioning. A
    capacity observation before slot acquisition can expire while waiting.

    Before consuming the space the next child needs, prune idle cache entries.
    Below the floor run the full collector and remeasure before admitting work.
    """
    from molt.disk_capacity import (
        BatchReservation,
        DiskCapacityError,
        build_capacity_shortfall,
        minimum_headroom_bytes,
        reclaim_target_bytes,
        require_build_capacity,
        scratch_budget_bytes,
    )
    from molt.dx import canonical_toolchain_root

    paths = [
        stage,
        checkout,
        target,
        canonical_toolchain_root(checkout, env, require_exists=False),
    ]
    measure = None
    wsl_mount = None
    if host.wsl_distribution:
        if host.wsl_vhdx is None:
            raise ValueError(f"{host.name}: WSL capacity requires the admitted VHDX")
        wsl_mount = Path("/mnt/c")
        paths.append(wsl_mount)
        measure = wsl_host_room(host.wsl_vhdx)
    if not builds:
        from molt.disk_capacity import require_scratch_capacity

        try:
            require_scratch_capacity(paths, env=env, measure_free_bytes=measure)
        except DiskCapacityError:
            collect_farm_targets(
                host, required_free_bytes=reclaim_target_bytes(env), environ=env
            )
            require_scratch_capacity(paths, env=env, measure_free_bytes=measure)
        return BatchReservation(scratch_budget_bytes(env))
    growth = (
        build_bytes if build_bytes is not None else host.proof_build_gb * 1024**3
    ) + scratch_budget_bytes(env)
    if host.os is not authorities().HostOS.LINUX:
        require_build_capacity(
            paths, env=env, measure_free_bytes=measure, committed_bytes=growth
        )
        return BatchReservation(growth)
    if host.custody_root is None:
        raise ValueError(f"{host.name}: no admitted farm custody root")
    root = Path(host.custody_root)
    # A numbered lease commits its growth before the first gate. Another
    # holder has already paid for its own workspace, but shares our backing.
    peers = 0
    if held_slot_fd is not None:
        from molt.file_locks import _release_file_lock, _try_acquire_file_lock

        own = os.fstat(held_slot_fd)
        for lock in worker_slot_locks(host):
            if not lock.exists() or os.path.samestat(own, lock.lstat()):
                continue
            handle = _try_acquire_file_lock(lock, create=False)
            if handle is None:
                # A peer may still be publishing its intent, or running an
                # older controller. Never substitute our own build for it.
                try:
                    peers += _worker_marker(lock)[2]
                except (OSError, ValueError):
                    peers += host.proof_build_gb * 1024**3 + scratch_budget_bytes(env)
            else:
                _release_file_lock(handle)

    def batch_capacity() -> DiskCapacityReceipt | DiskCapacityError:
        result = build_capacity_shortfall(
            paths,
            env=env,
            artifact_root=root,
            measure_free_bytes=measure,
            committed_bytes=growth,
            backing_commitment_bytes=peers,
        )
        if isinstance(result, DiskCapacityError):
            terms = dict(
                slot_growth=growth - scratch_budget_bytes(env),
                scratch=scratch_budget_bytes(env),
            )
            if any(
                p.required_bytes >= minimum_headroom_bytes(env) + growth + peers
                for p in result.rejected
            ):
                terms.update(host_floor=minimum_headroom_bytes(env), peers=peers)
            return DiskCapacityError(
                f"dominant={max(terms, key=terms.__getitem__)} {terms}: {result.message}",
                result.diagnostic,
                rejected=result.rejected,
                roots=result.roots,
            )
        return result

    admission = batch_capacity()
    goal = max(reclaim_target_bytes(env), minimum_headroom_bytes(env) + growth + peers)
    if not isinstance(admission, DiskCapacityError):
        if admission.below_reclaim_target(stage, goal):
            collect_farm_targets(
                host,
                required_free_bytes=goal,
                environ=env,
                held_slot_fd=held_slot_fd,
                proactive=True,
            )
        return BatchReservation(growth)
    device = root.stat().st_dev
    for probe in admission.rejected:
        if probe.error is not None or probe.measured_path is None:
            raise admission
        if (
            probe.measured_path != wsl_mount
            and probe.measured_path.stat().st_dev != device
        ):
            raise admission

    def wsl_room(path: Path) -> int:
        assert measure is not None and wsl_mount is not None
        return min(measure(path), measure(wsl_mount))

    collect_farm_targets(
        host,
        required_free_bytes=goal,
        measure_free=wsl_room if measure is not None else None,
        environ=env,
        held_slot_fd=held_slot_fd,
    )
    second = batch_capacity()
    if isinstance(second, DiskCapacityError):
        raise second
    return BatchReservation(growth)


def check_worker_toolchains(
    root: Path, names: tuple[str, ...], *, allow_split: bool
) -> tuple[dict, dict[str, str]]:
    from molt.cli.setup_readiness import (
        proof_toolchain_policies,
        probe_proof_toolchains,
    )

    from tools.proof_plan import (
        _provision_checkout_inputs,
        project_toolchains,
        toolchain_closure,
    )

    policies = proof_toolchain_policies(root, names)
    # Provision checkout inputs from their locks before any probe, as the
    # run's own admission does (proof_plan.admit_toolchains). Probing first
    # refused runs for a browser-acorn tree the run would have installed.
    closure = toolchain_closure(policies, names)
    projection = project_toolchains(policies, closure, environ=os.environ, root=root)
    provisioning = _provision_checkout_inputs(
        policies, closure, root=root, environment={**os.environ, **projection.delta}
    )
    fingerprints = {}
    refused = {}
    projected: dict[str, str] = {}
    # A split landing can hand off gates whose declared closure belongs to a
    # different host. A standalone command needs its entire closure here.
    for selection in ((name,) for name in names) if allow_split else (names,):
        try:
            admitted = probe_proof_toolchains(
                root, policies, selection, {**os.environ, **projected}
            )
        except ValueError as exc:
            # A failed provision is the reason the probe found nothing.
            reason = str(exc) if provisioning is None else f"{exc}; {provisioning}"
            if not allow_split:
                raise ValueError(reason) from exc
            refused[selection[0]] = reason[:2000]
        else:
            fingerprints.update(admitted.fingerprints)
            projected.update(admitted.environment)
    return {
        "toolchains": [name for name in names if name not in refused],
        "refused": refused,
        "fingerprints": fingerprints,
    }, projected


def preflight_worker(
    record: dict, stage: Path, *, allow_split: bool
) -> tuple[dict[str, str], dict]:
    from molt.checkout_provisioning import selected_development_environment
    from molt.source_root import MOLT_SOURCE_ROOT_ENV
    from tools.venv_exec import venv_env, venv_python

    checkout = Path(record["checkout"])
    env = worker_environment(record)
    instruction = "Run `molt doctor --strict` in this worker environment and `molt setup` for provisioning instructions."
    generation = selected_development_environment(checkout, env)
    if generation is None:
        raise ValueError(
            f"worker development environment is not provisioned. {instruction}"
        )
    python = venv_python(generation)
    env = dict(venv_env(venv=generation, env=env, managed=True))
    env["PYTHONPATH"] = os.pathsep.join((str(checkout), str(checkout / "src")))
    require_pinned_uv(
        env.get("PATH", ""), host_uv(record_host(record)), record["host"]["name"]
    )
    # The subject owns the manifests and interpreter. The controller owns the
    # checking code and its subprocess guard, including for older publications.
    # -P keeps the subject cwd from selecting tools over the controller path.
    result = authorities()._guarded_run(
        [
            str(python),
            "-B",
            "-P",
            "-c",
            "import json,pathlib,sys; "
            "from tools.trunk_loop import check_worker_toolchains; "
            "print(json.dumps(check_worker_toolchains(pathlib.Path.cwd(),tuple(json.loads(sys.argv[1])),allow_split=sys.argv[2]=='1')))",
            json.dumps(record["selection"]["toolchains"]),
            "1" if allow_split else "0",
        ],
        cwd=checkout,
        env={
            **env,
            MOLT_SOURCE_ROOT_ENV: str(_REPO_ROOT),
            "PYTHONPATH": os.pathsep.join((str(_REPO_ROOT), str(_REPO_ROOT / "src"))),
        },
        timeout=900,
    )
    (stage / "admission.log").write_text(
        result.stdout + result.stderr, encoding="utf-8"
    )
    if result.returncode:
        raise ValueError(
            f"selected toolchain admission refused. {instruction}\n{result.stderr[-4000:]}"
        )
    admission, projected = json.loads(result.stdout)
    for name, reason in admission["refused"].items():
        admission["refused"][name] = f"{reason}\n{instruction}"
    # Split gates project each admitted closure from the original baseline.
    return (env if allow_split else {**env, **projected}), admission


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


RUN_LOCK = "trunk-worker.run.lock"
PRECHECK_RUN_LOCK = "trunk-worker.precheck.lock"
POSTSUBMIT_RUN_LOCK = "trunk-worker.postsubmit.lock"


class WorkerAdmission(NamedTuple):
    work_dir: Path
    minimum: Demand
    commitment: int
    enforcement: MemoryEnforcement


def _worker_marker(path: Path) -> tuple[cross_run.FarmPurpose, int, int]:
    """Only the PID and descriptor that still refer to this lock can name it."""
    header, amount = path.read_text(encoding="ascii").splitlines()
    intent, pid, fd = header.split()
    if not path.samefile(f"/proc/{int(pid)}/fd/{int(fd)}") or int(amount) <= 0:
        raise ValueError("unbound slot")
    return authorities().FarmPurpose(intent), int(pid), int(amount)


class WorkerSlot(NamedTuple):
    """A service lifetime lock and optionally a numbered build grant."""

    lock: _FileLockHandle
    index: int | None


def _acquire_worker_slot(
    stage_root: Path,
    locks: tuple[Path, ...],
    *,
    purpose: cross_run.FarmPurpose,
    arrival_ns: int,
    numbered: bool,
    cost_seconds: int = 0,
    retire_idle: Callable[[int], None] = lambda _index: None,
    admission: WorkerAdmission | None = None,
    report_phase: ReportPhase = ignore_phase,
    keep_room: Callable[[], None] | None = None,
) -> WorkerSlot:
    """Take one of the host's worker locks, waiting for a free one.

    Each run has its own staged worktree, so runs are independent; the slot
    count bounds the host's concurrent memory (``max_workers`` in
    tools/cross_hosts.toml). A busy host queues the run, as a remote
    execution scheduler queues actions, instead of refusing it. Waiters take
    slots by projected finish with a finite head start for each purpose.
    When the first poller won, a run waited
    4,807 s while younger runs took slots (2026-12-07). A dead waiter's ticket unlocks and leaves the queue.

    The holder retires the old target under its own lock. Capacity is
    checked once the lease is held by require_worker_capacity.

    ``keep_room`` takes a try's place on a host whose kernel holds each grant.
    It runs while a slot is free, and other work never takes the last free slot
    from a living try. Work that holds a slot therefore never waits for a try
    that waits for its slot.
    """
    from molt.file_locks import (
        FileLockTimeout,
        _release_file_lock,
        _try_acquire_file_lock,
    )
    from molt.host_capacity import (
        HostWorkClass,
        MemoryEnforcement,
        _claim,
        _drop_ticket,
        _take_ticket,
        development_window,
        preceding_ticket,
        tries_live,
        try_passes,
    )

    deadline = time.monotonic() + WORKER_SLOT_WAIT_S

    def service_lock() -> WorkerSlot | str:
        # Maintenance probes these locks exclusively. A target-free
        # postsubmit must remain visible to the placement probe.
        name = {
            authorities().FarmPurpose.POSTSUBMIT: POSTSUBMIT_RUN_LOCK,
            authorities().FarmPurpose.PRECHECK: PRECHECK_RUN_LOCK,
        }.get(purpose, RUN_LOCK)
        handle = _try_acquire_file_lock(stage_root / name, shared=True)
        return (
            WorkerSlot(handle, None)
            if handle is not None
            else "farm host in maintenance"
        )

    if not numbered and admission is None:
        # In particular, reclamation must be able to unblock queued writers.
        while isinstance(result := service_lock(), str):
            if time.monotonic() >= deadline:
                raise FileLockTimeout(result)
            time.sleep(1)
        return result
    enforcement = (
        MemoryEnforcement.GUARD if admission is None else admission.enforcement
    )
    # Where the kernel holds each grant, admission sums them. Elsewhere no
    # service of one class may start beside the other.
    exclusive = admission is not None and enforcement is MemoryEnforcement.GUARD
    queue = stage_root / "trunk-worker.queue"
    if type(cost_seconds) is not int or cost_seconds < 0:
        raise ValueError("invalid farm work estimate")
    # No job can consume more than the worker service lifetime.
    ticket, held = _take_ticket(
        queue,
        purpose.slot_rank,
        arrival_ns=arrival_ns,
        # A comparison must not lose its priority to a shorter product
        # while its other arm holds a slot. Arrival still provides aging.
        cost_seconds=0
        if purpose is authorities().FarmPurpose.PRECHECK
        else min(cost_seconds, int(ORPHANED_RUN_AGE.total_seconds())),
        claim=b""
        if admission is None
        else _claim(purpose.work_class, admission.minimum),
    )
    passes = try_passes(enforcement, purpose.work_class)

    def is_free(path: Path) -> bool:
        probe = _try_acquire_file_lock(path)
        if probe is not None:
            _release_file_lock(probe)
        return probe is not None

    def on_locked() -> None:
        if keep_room is not None and (not numbered or any(map(is_free, locks))):
            keep_room()

    def claim() -> WorkerSlot | str:
        # Serialize the check and publication with both competing workers
        # and the first gate lease. Never retain a slot on a refusal.
        window = (
            development_window(
                admission.work_dir,
                purpose.work_class,
                admission.minimum,
                enforcement,
                on_locked,
            )
            if admission is not None and not purpose.integration
            else contextlib.nullcontext()
        )
        with window as refusal:
            if refusal is not None:
                return refusal
            # The development lock covers the probe through publication.
            # A shared service lock protects gaps between resource grants.
            if exclusive:
                for peer, name in (
                    (authorities().FarmPurpose.PRECHECK, PRECHECK_RUN_LOCK),
                    (authorities().FarmPurpose.EXEC, RUN_LOCK),
                ):
                    if purpose.work_class.conflicts_with(peer.work_class):
                        probe = _try_acquire_file_lock(stage_root / name)
                        if probe is None:
                            return f"live service under {name}"
                        _release_file_lock(probe)
            free = []
            blockers = []
            for index, path in enumerate(locks):
                if is_free(path):
                    free.append(index)
                    continue
                try:
                    peer, pid, _ = _worker_marker(path)
                except (OSError, ValueError):
                    blockers.append(f"{path.name} (unidentified holder)")
                    if exclusive and not purpose.integration:
                        return blockers[-1]
                else:
                    blockers.append(f"{path.name} ({peer.value} pid {pid})")
                    if exclusive and purpose.work_class.conflicts_with(peer.work_class):
                        return blockers[-1]
            if not numbered:
                return service_lock()
            if not free:
                return ", ".join(blockers)
            if (
                len(free) == 1
                and admission is not None
                and enforcement is MemoryEnforcement.CGROUP
                and purpose.work_class is not HostWorkClass.TRY_RUN
                and tries_live(admission.work_dir)
            ):
                return f"{locks[free[0]].name} kept for a try"
            handle = _try_acquire_file_lock(locks[free[0]])
            if handle is None:
                return f"{locks[free[0]].name} changed hands"
            try:
                if admission is not None:
                    marker = f"{purpose.value} {os.getpid()} {handle.file.fileno()}\n{admission.commitment}\n"
                    handle.file.truncate(0)
                    handle.file.write(marker.encode("ascii"))
                    handle.file.flush()
                return WorkerSlot(handle, free[0])
            except BaseException:
                _release_file_lock(handle)
                raise

    try:
        previous = None
        while True:
            earlier = preceding_ticket(queue, ticket, passes)
            result = claim() if earlier is None else f"earlier ticket {earlier.name}"
            if isinstance(result, WorkerSlot):
                try:
                    if result.index is not None:
                        retire_idle(result.index)
                except BaseException:
                    _release_file_lock(result.lock)
                    raise
                return result
            if result != previous:
                print(f"farm wait: {queue} for {result}", flush=True)
                report_phase(TryPhase.WAITING, result)
                previous = result
            if time.monotonic() >= deadline:
                raise FileLockTimeout(
                    f"no trunk worker admission among {len(locks)} slots: {result} "
                    f"for {WORKER_SLOT_WAIT_S} s"
                )
            time.sleep(5)
    finally:
        _drop_ticket(ticket, held)


# The smallest proof that the kernel holds a grant: a tree that needs four times
# its limit.
_ENFORCEMENT_PROOF_BYTES = 16 * 1024**2


def admit_memory_enforcement(host: cross_run.Host, stage: Path) -> WorkerCgroup | None:
    """Prove that the kernel holds leases here, if the inventory says so.

    The worker's service must keep running when the kernel stops one gate. The
    service's own properties say it, and one small tree over its limit shows it.
    """
    from molt.host_capacity import MemoryEnforcement
    from molt.lease_cgroup import CustodyRefusal, CustodyRefused, WorkerCgroup

    if host.memory_enforcement is MemoryEnforcement.GUARD:
        return None
    query = _COMMANDS.start_owned(
        [
            "systemctl",
            "--user",
            "show",
            "--property=DelegateControllers,OOMPolicy",
            farm_service(str(stage)),
        ],
        stdout=subprocess.PIPE,
        text=True,
        encoding="utf-8",
    )
    output, _ = query.communicate()
    unit = dict(row.split("=", 1) for row in output.splitlines() if "=" in row)
    if (
        query.returncode != 0
        or "memory" not in unit.get("DelegateControllers", "").split()
        or unit.get("OOMPolicy") != "continue"
    ):
        raise CustodyRefused(CustodyRefusal.UNIT, f"{host.name}: {unit}")
    custody = WorkerCgroup.enter()
    lease = custody.lease("preflight", _ENFORCEMENT_PROOF_BYTES)
    try:
        gate = lease.gate()
        need = 4 * _ENFORCEMENT_PROOF_BYTES
        # ``tail`` keeps all of its input in memory.
        process = _COMMANDS.start_owned(
            ["/bin/sh", "-c", f"head -c {need} /dev/zero | tail -c {need} >/dev/null"],
            preexec_fn=gate.enter,
        )
        returncode = process.wait()
        if returncode == 0 or gate.memory_stop() is None:
            raise CustodyRefused(
                CustodyRefusal.UNPROVEN, f"{host.name}: exit {returncode}"
            )
    finally:
        lease.close()
    print(f"farm memory: the kernel holds each lease below {custody.path}", flush=True)
    return custody


def retain_linux_slot(stage: Path, lock: _FileLockHandle) -> None:
    """Store a copy of the held flock through the service's stop operation."""
    fd = lock.file.fileno()
    proc = _COMMANDS.start_owned(
        ["systemd-notify", f"--fd={fd}", "--fdname=slot", "FDSTORE=1"],
        pass_fds=(fd,),
    )
    if proc.wait() != 0:
        raise RuntimeError("the farm service refused its worker slot lock")
    query = _COMMANDS.start_owned(
        [
            "systemctl",
            "--user",
            "show",
            "--property=NFileDescriptorStore",
            "--value",
            farm_service(str(stage)),
        ],
        stdout=subprocess.PIPE,
        text=True,
        encoding="utf-8",
    )
    output, _ = query.communicate()
    if query.returncode != 0 or output.strip() != "1":
        raise RuntimeError("the farm service did not retain its worker slot lock")


def launch_worker(record_path: Path) -> int:
    """A process launcher can hand its worker to the same Linux service."""
    stage = record_path.parent
    record = read_run(record_path)
    host, _ = transfer_for_record(record)
    if host.os is not authorities().HostOS.LINUX:
        return worker(record_path)
    if (stage / ".molt-owner").read_text(encoding="utf-8").strip() != record["nonce"]:
        raise ValueError("remote staging ownership changed")
    argv = [
        sys.executable,
        "-B",
        str(Path(__file__).resolve()),
        "_service-worker",
        "--record",
        str(record_path),
    ]
    session = [
        "/bin/sh",
        "-ec",
        user_service_environment() + 'exec "$@"',
        "farm-service",
    ]
    with interrupt_on_termination():
        process = _COMMANDS.start_owned(
            [
                *session,
                *linux_worker_service(
                    host, argv, str(_REPO_ROOT), str(stage), acknowledge_start=False
                ),
            ]
        )
        try:
            return process.wait()
        except KeyboardInterrupt:
            stop = _COMMANDS.start_owned(
                [
                    *session,
                    "systemctl",
                    "--user",
                    "stop",
                    "--",
                    farm_service(str(stage)),
                ]
            )
            if stop.wait() != 0:
                raise RuntimeError("could not stop the farm worker service")
            process.wait()
            raise


@contextlib.contextmanager
def cell_resources(
    record: dict,
    cell: str,
    purpose: cross_run.FarmPurpose,
    argv: list[str],
    child: dict[str, str],
    report_phase: ReportPhase = ignore_phase,
    custody: WorkerCgroup | None = None,
) -> Iterator[LeaseCgroup | None]:
    """Own the CPU and memory grant through the proof child's exit.

    On a host whose kernel holds each grant, the child runs in the cgroup that
    this yields: the receipt writer in one leaf, each command in another.

    A landing has its own per-batch scheduler. A direct plan command
    previously took a numbered writer lock but no development lease.
    """
    if "landing" in record:
        yield None
        return
    from molt import host_capacity
    from tools.molt_dev_gates import cell_work_demand
    from tools.proof_plan import ProofCommand

    checkout = Path(record["checkout"])
    command = ProofCommand(cell, record["selection"]["commands"][cell])
    with host_capacity.host_work_slot(
        host_capacity.host_work_dir(checkout, child),
        label=f"proof {cell} ({record['run_id']})",
        work=purpose.work_class,
        demand=cell_work_demand(command, checkout, host_capacity.execution_cpu_count()),
        say=lambda line: print(line, flush=True),
        on_wait=lambda holder: report_phase(TryPhase.WAITING, holder),
        custody=custody,
    ) as admission:
        report_phase(TryPhase.RUNNING, "")
        lease = admission.lease
        if lease is not None:
            argv.extend(("--cpu-grant", str(lease.cpus)))
            child.update(host_capacity.held_slot_environment())
            child["MOLT_DIFF_MAX_JOBS"] = str(lease.cpus)
            if lease.limit_bytes is not None:
                child[host_capacity.MEMORY_SLICE_ENV] = str(lease.limit_bytes)
            print(
                f"farm lease: {cell} cpus={lease.cpus} bytes={lease.memory_bytes} "
                f"limit={lease.limit_bytes} waited={admission.waited_seconds:.3f}s",
                flush=True,
            )
        yield admission.cgroup


def worker(record_path: Path) -> int:
    started = time.monotonic()
    stage = record_path.parent
    phases = PhaseRecord(stage / PHASE_RECORD)
    # Bind standard streams before loading repository authorities. No
    # PowerShell redirection (which writes UTF-16) and no inherited SSH pipe.
    bind_standard_streams(stage / "worker.log")
    authorities()
    record = read_run(record_path)
    host, _ = transfer_for_record(record)
    inherited_slot = host.os is authorities().HostOS.LINUX
    status = TerminalStatus.INFRASTRUCTURE
    cells = []
    lock = None
    target = None
    env = None
    workspace: Path | None = None
    slot_acquired_at: datetime | None = None
    unresolved_child = False
    # A landing waits for the host's integration slot before it takes a
    # worker slot, so a queued landing holds no slot another run could use.
    # A try's place is held here too, to the run's end.
    holds = contextlib.ExitStack()
    memory_custody = None
    held_work_dir = None
    try:
        if (stage / ".molt-owner").read_text(encoding="utf-8").strip() != record[
            "nonce"
        ]:
            raise ValueError("remote staging ownership changed")
        from molt import artifact_index, host_capacity
        from tools.cross_run import FarmPurpose

        purpose = (
            FarmPurpose(record["landing"]["purpose"])
            if "landing" in record
            else FarmPurpose.EXEC
        )
        if inherited_slot:
            memory_custody = admit_memory_enforcement(host, stage)
            reclaim_farm_host_temp(host, Path(record["host"]["custody_root"]))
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
        # A preceding controller can send a gate the candidate refuses.
        # Admission needs its storage effect before starting the executor.
        try:
            demand = FarmDemand.selected(record["cells"], record.get("landing"))
        except (KeyError, TypeError, ValueError) as exc:
            from tools.trunk_landing import landing_result

            if record["cells"] != ["landing"] or "landing" not in record:
                raise
            directory = stage / "landing"
            directory.mkdir(exist_ok=False)
            result = landing_result(record["landing"])
            result["error"] = failure_text(exc)
            write_json(directory / "receipt.json", result)
            cells.append({"id": "landing", "returncode": 1, "receipt": True})
            return 1
        env, admission = preflight_worker(
            record, stage, allow_split="landing" in record
        )
        if purpose.integration:
            held_work_dir = host_capacity.host_work_dir(Path(record["checkout"]), env)
            holds.enter_context(
                host_capacity.host_work_slot(
                    held_work_dir,
                    label=f"farm landing {record['run_id']}",
                    work=host_capacity.HostWorkClass.INTEGRATION,
                    say=lambda line: print(line, flush=True),
                    on_wait=lambda holder: phases.report(TryPhase.WAITING, holder),
                )
            )
        custody = Path(record["host"]["custody_root"])

        def retire_resident(index: int) -> None:
            # A Linux run builds in its stage's own target, so a slot's
            # resident target has no writer. The slot lock's holder ends it.
            from molt.file_publication import durable_remove_path

            resident = slot_cargo_target(custody, index).parents[1]
            if resident.exists():
                durable_remove_path(resident)
                print(f"{host.name}: retired resident target {resident}", flush=True)

        # A work estimate is optional. Only the ticket owner assigns the
        # priority of a request with no measured or declared duration.
        cost_seconds = record.get("cost_seconds", 0)
        worker_admission = None
        keep_room = None
        if inherited_slot and demand.needs_admission(purpose):
            from molt.disk_capacity import scratch_budget_bytes

            worker_admission = WorkerAdmission(
                host_capacity.host_work_dir(Path(record["checkout"]), env),
                placed_minimum(record, host.name),
                demand.backing_bytes(host) + scratch_budget_bytes(env)
                if demand.shared
                else 0,
                host.memory_enforcement,
            )
            if (
                memory_custody is not None
                and purpose.work_class is host_capacity.HostWorkClass.TRY_RUN
            ):
                place = host_capacity.TryPlaceHold(
                    worker_admission.work_dir,
                    arrival_ns(record),
                    placed_batch(record, host.name),
                )
                holds.callback(place.close)
                keep_room = place.take
        slot = _acquire_worker_slot(
            stage.parent,
            worker_slot_locks(host),
            admission=worker_admission,
            numbered=demand.shared or not inherited_slot,
            cost_seconds=cost_seconds,
            purpose=purpose,
            arrival_ns=arrival_ns(record),
            retire_idle=retire_resident if inherited_slot else lambda _index: None,
            report_phase=phases.report,
            keep_room=keep_room,
        )
        lock = slot.lock
        slot_acquired_at = datetime.now(UTC)
        print(
            f"farm admission: purpose={purpose} rank={purpose.slot_rank} target={demand.access.value} "
            f"cost_seconds={cost_seconds} slot={slot.index} admitted={slot_acquired_at.isoformat()}",
            flush=True,
        )
        from molt.file_locks import _release_file_lock

        def release_host_lock() -> None:
            _release_file_lock(lock, unlock=not inherited_slot)

        # The canonical waiter registers its wait later: on shutdown the
        # child closes before its source use and then this host lease.
        atexit.register(release_host_lock)
        phases.report(TryPhase.ADMITTED, "")
        admitted = time.monotonic()
        if inherited_slot:
            retain_linux_slot(stage, lock)
            write_json(stage / "worker-slot.json", slot.index)
            if slot.index is not None and host.slot_image_bytes is not None:
                workspace = place_slot_outputs(
                    host, slot.index, stage, Path(record["checkout"]), env
                )
        from molt.file_publication import resolve_owned_path

        if slot.index is not None and not inherited_slot:
            target = resolve_owned_path(
                slot_cargo_target(Path(record["host"]["custody_root"]), slot.index)
            )
            env.update(
                CARGO_TARGET_DIR=str(target), MOLT_DIFF_CARGO_TARGET_DIR=str(target)
            )
        checkout = Path(record["checkout"])
        slot_fd = lock.file.fileno() if inherited_slot else None
        reservation = None
        if demand.reclaim_bytes is not None:
            from molt.disk_capacity import (
                _default_measure_free_bytes,
                reclaim_target_bytes,
            )

            deficit = demand.reclaim_bytes
            goal = (
                _default_measure_free_bytes(custody) + deficit
                if deficit
                else reclaim_target_bytes(env)
            )
            collect_farm_targets(
                host,
                required_free_bytes=goal,
                environ=env,
                backing_deficit=deficit > 0,
            )
        else:
            reservation = require_worker_capacity(
                host,
                checkout,
                stage,
                Path(env["CARGO_TARGET_DIR"]),
                env,
                held_slot_fd=slot_fd if slot.index is not None else None,
                builds=demand.builds,
                build_bytes=demand.build_bytes,
            )
        if target is not None:
            root = target.parent.parent
            root.mkdir(parents=True, exist_ok=True)
            if (
                artifact_index.record_artifact(
                    target, root=root, lease=None, used_at=time.time()
                )
                is None
            ):
                raise RuntimeError(f"farm slot {target} is outside its storage index")
            artifact_index.touch_artifact(target, root=root)
        if held_work_dir is not None:
            # The executor's own request must see this hold, or it would wait
            # for its own worker forever.
            if host_capacity.host_work_dir(Path(record["checkout"]), env) != (
                held_work_dir
            ):
                raise ValueError("the executor resolves another host-work directory")
            env.update(host_capacity.held_slot_environment())
        from molt.dx import bind_repo_src_pythonpath
        from tools.venv_exec import venv_python

        python = str(venv_python(Path(env["UV_PROJECT_ENVIRONMENT"])))
        roots = fixture_roots(record, env)
        write_json(
            stage / "provision.json",
            {
                "python": python,
                "toolchains": record["selection"]["toolchains"],
                "admission": admission,
                "fixture_roots": roots,
            },
        )
        (stage / "trunk_timings.py").write_text(TIMINGS_PLUGIN, encoding="utf-8")
        env["PYTHONPATH"] += os.pathsep + str(stage)
        env["MOLT_FARM_RUN_RECORD"] = str(record_path.resolve())
        status = TerminalStatus.SUCCESS
        for cell in record["cells"]:
            directory = stage / cell
            directory.mkdir(exist_ok=False)
            child = dict(env)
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
                bind_repo_src_pythonpath(_REPO_ROOT, child)
                argv = [
                    python,
                    "-B",
                    str(_REPO_ROOT / "tools" / "trunk_landing.py"),
                    "--record",
                    str(record_path),
                    "--output",
                    str(directory),
                ]
                if reservation is not None:
                    argv.extend(("--reserved-bytes", str(reservation.bytes)))
                if slot_fd is not None:
                    argv.extend(("--slot-fd", str(slot_fd)))
                if (bound := record.get("try_seconds_left")) is not None:
                    # The host has one monotonic clock for all its processes.
                    argv.extend(("--ends-at", str(started + bound)))
                if (left := record.get("try_run_seconds_left")) is not None:
                    argv.extend(("--run-ends-at", str(admitted + left)))
            with cell_resources(
                record, cell, purpose, argv, child, phases.report, memory_custody
            ) as lease_cgroup:
                write_json(
                    directory / "cmd.json",
                    {
                        "argv": argv,
                        "commit": record["commit"],
                        "cwd": record["checkout"],
                    },
                )
                from tools.detached_execution import _exec_wait_rc

                with (
                    chdir(record["checkout"]),
                    (directory / "run.log").open(
                        "w", encoding="utf-8", buffering=1
                    ) as log,
                ):
                    returncode = _exec_wait_rc(
                        argv,
                        child,
                        log,
                        pass_fds=(
                            (slot_fd,)
                            if slot_fd is not None and "landing" in record
                            else ()
                        ),
                        memory_cgroup=(
                            None if lease_cgroup is None else lease_cgroup.writer()
                        ),
                    )
                memory_stop = lease_cgroup and lease_cgroup.memory_stop()
            (directory / "rc").write_text(str(returncode) + "\n", encoding="ascii")
            result: dict[str, object] = {
                "id": cell,
                "returncode": returncode,
                "receipt": True,
            }
            if memory_stop is not None:
                print(
                    f"{cell}: memory stop: the kernel stopped its process tree at "
                    f"the lease's grant (peak {memory_stop} bytes)",
                    file=sys.stderr,
                )
            receipt_path = directory / "receipt.json"
            if not receipt_path.is_file():
                # The child already closed. Preserve its run log and stop
                # without claiming a completed cell or inventing a receipt.
                print(
                    f"{cell} exited {returncode} without a receipt (see run.log)",
                    file=sys.stderr,
                )
                status = TerminalStatus.INFRASTRUCTURE
                break
            receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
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
            cells.append(result)
            if memory_stop is not None:
                # An older candidate's guard makes no gate. The kernel then
                # stops one process, and pytest reports a test failure.
                status = TerminalStatus.INFRASTRUCTURE
                break
            if (
                "landing" in record
                and TerminalStatus(receipt.get("status"))
                is TerminalStatus.INFRASTRUCTURE
            ):
                status = TerminalStatus.INFRASTRUCTURE
                break
            if (
                "landing" in record
                and TerminalStatus(receipt.get("status")) is TerminalStatus.UNPROVEN
            ):
                status = TerminalStatus.UNPROVEN
                break
            if receipt.get("execution", {}).get("global_stop_triggered"):
                status = TerminalStatus.INFRASTRUCTURE
                break
            if returncode:
                status = TerminalStatus.FAILURE
                # Cells are independent selections; preserve this failure and
                # continue the next cell, never a dependent command batch.
        if not_run := [
            cell for cell in record["cells"] if not (stage / cell / "rc").exists()
        ]:
            print(f"not run after the stop: {', '.join(not_run)}", file=sys.stderr)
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
            terminal = SERVICE_TERMINAL_RECORD if inherited_slot else TERMINAL_RECORD
            publish_worker_result(
                record,
                stage,
                cells,
                status,
                terminal=terminal,
                slot_acquired_at=slot_acquired_at,
            )
            if workspace is not None:
                print(
                    f"slot workspace end: {workspace} used={disk_usage(workspace).used}",
                    flush=True,
                )
            elif inherited_slot and env is not None:
                try:
                    release_farm_run_scratch(Path(record["checkout"]), env)
                except (OSError, ValueError) as error:
                    print(f"farm run scratch retained: {error}", file=sys.stderr)
            if target is not None:
                try:
                    artifact_index.touch_artifact(target, root=target.parent.parent)
                except OSError as error:
                    print(f"farm slot last use: {error}", file=sys.stderr)
            if lock is not None:
                atexit.unregister(release_host_lock)
                release_host_lock()
            holds.close()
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
    record: dict,
    stage: Path,
    cells: list,
    status: TerminalStatus,
    *,
    terminal: str,
    slot_acquired_at: datetime | None,
) -> None:
    """Publish completion only after the existing detached owner closed."""
    from molt.disk_capacity import require_storage_capacity

    sys.stdout.flush()
    sys.stderr.flush()
    for cell in record["cells"]:
        directory = stage / cell
        directory.mkdir(exist_ok=True)
        for name in ("worker.log", "admission.log", "provision.json"):
            source = stage / name
            if source.exists():
                shutil.copyfile(source, directory / name)
    postsubmit = (
        record.get("landing", {}).get("purpose") == authorities().FarmPurpose.POSTSUBMIT
    )
    name = (
        ResultArchive.ZSTD if postsubmit and shutil.which("zstd") else ResultArchive.ZIP
    )
    archive = stage / name
    members = [
        (item, zipfile.ZipInfo.from_file(item, item.relative_to(stage).as_posix()))
        for cell in record["cells"]
        for item in sorted((stage / cell).rglob("*"))
        if item.is_file()
    ]
    # Include both ZIP headers and the filename in both headers per file.
    zip_bytes = 128 + sum(
        info.file_size + 256 + 2 * len(info.filename.encode("utf-8"))
        for _, info in members
    )
    require_storage_capacity(
        (stage,),
        kind="integration-receipts",
        additional_bytes=zip_bytes * (3 if name is ResultArchive.ZSTD else 2),
    )
    with _result_zip(archive, "x") as output:
        for item, info in members:
            info.compress_type = output.compression
            with item.open("rb") as source, output.open(info, "w") as member:
                shutil.copyfileobj(source, member)
    write_json(
        stage / terminal,
        {
            "schema": SCHEMA,
            "commit": record["commit"],
            "run_id": record["run_id"],
            "status": status,
            "cells": cells,
            "archive": name,
            "archive_bytes": archive.stat().st_size,
            "archive_sha256": digest(archive),
            "slot_acquired_at": slot_acquired_at.isoformat()
            if slot_acquired_at is not None
            else None,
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
    add_cost_argument(run)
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
    retirement_subject = retire.add_mutually_exclusive_group(required=True)
    retirement_subject.add_argument("--host")
    retirement_subject.add_argument("--record", type=Path)
    retire.add_argument("--inventory", type=Path)
    retire.add_argument("--after-collector", action="store_true")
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
    for entry in ("_worker", "_service-worker"):
        internal = sub.add_parser(entry, help=argparse.SUPPRESS)
        internal.add_argument("--record", type=Path, required=True)
    args = parser.parse_args(argv)
    if args.action == "_worker":
        return launch_worker(args.record)
    if args.action == "_service-worker":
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
            return 0 if state in (None, RunState.CANCELLED) else 1
        if args.action == "retire":
            inventory = (
                None
                if args.inventory is None
                else tuple(authorities().parse_inventory(args.inventory))
            )
            if args.record is not None:
                if args.after_collector:
                    finish_collection(args.record, inventory)
                status = retire_record(args.record, inventory=inventory)
                print(f"trunk-loop: {args.record} {status}")
                return 0 if status is RemoteRetirement.RETIRED else 1
            outcomes = retire_terminal_runs(args.host, inventory=inventory)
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

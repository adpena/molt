"""Execute Mac-selected landing gates on the farm; publication stays on the Mac.

The existing trunk runner owns transport, source staging, detachment and collection.
The ordinary landing executor owns gate guards, admission and failure classification.
"""

from __future__ import annotations

import argparse
import contextlib
from collections.abc import Callable, Iterator, Mapping, Sequence
from datetime import UTC, datetime
from dataclasses import asdict, replace
import shlex
from dataclasses import dataclass
import hashlib
import json
import math
import os
from pathlib import Path
import subprocess
import sys
import time
from types import MappingProxyType
from typing import TYPE_CHECKING, NamedTuple, TypedDict, TypeVar
from zipfile import BadZipFile

_REPO_ROOT = Path(__file__).resolve().parents[1]
if str(_REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(_REPO_ROOT))

from tools.import_file import bind_repository_imports  # noqa: E402

bind_repository_imports(__file__)

from molt.host_capacity import MemoryEnforcement  # noqa: E402
from tools.cross_run import (  # noqa: E402
    ExecutionIdentity,
    SSH_CONNECT_TIMEOUT_S,
    FarmPurpose,
    Host,
    parse_inventory,
)
from tools.driver_errors import CandidateFailure, DriverError, GateStopped  # noqa: E402
from tools.molt_dev_gates import (  # noqa: E402
    GateHistory,
    GateObservation,
    GateVerdict,
    display,
)
from tools.molt_dev_policy import (  # noqa: E402
    FAST_LANDING_BUDGET,
    GateConfig,
    LandingMode,
    NotRun,
    SelectedGate,
    backend_prebuild_command,
)
from tools.proof_receipts import SourceTreeState  # noqa: E402
from tools.molt_dev_try_run import (  # noqa: E402
    PHASE_RECORD,
    PhaseRecord,
    TryRunClock,
    LOCK_HOLDER_WAIT_S,
    WORKER_SLOT_WAIT_S,
    TryPhase,
    ignore_phase,
)
from tools.trunk_loop import RunLimit as RunLimit  # noqa: E402

if TYPE_CHECKING:
    from molt.disk_capacity import BatchReservation
    from molt.host_capacity import Demand, HostBudget, Lease
    from tools.molt_dev_gates import GateRuntime

SCHEMA = "molt.remote-landing.v2"
# The connection may take ssh's whole connect timeout (a WSL guest that has
# idled starts slowly). The probe script itself then needs a few seconds.
REACHABILITY_TIMEOUT_S = SSH_CONNECT_TIMEOUT_S + 15


def _inventory_path(repo: Path) -> Path:
    from tools.controller_source import controller_for_source

    controller = controller_for_source(_REPO_ROOT)
    return (controller.root if controller else repo) / "tools/cross_hosts.toml"


_HOST_SNAPSHOTS: dict[Path, tuple[Host, ...]] = {}


def _pin_hosts(inventory: Path) -> tuple[Host, ...]:
    hosts = tuple(parse_inventory(inventory)) if inventory.is_file() else ()
    _HOST_SNAPSHOTS[inventory] = hosts
    return hosts


def _pinned_hosts(inventory: Path) -> tuple[Host, ...]:
    hosts = _HOST_SNAPSHOTS.get(inventory)
    return _pin_hosts(inventory) if hosts is None else hosts


def farm_platform(
    repo: Path, purpose: FarmPurpose
) -> tuple[ExecutionIdentity, ...] | None:
    """The executor identities of the farm hosts eligible for ``purpose``,
    before planning: a cell any of them admits is selectable. Placement
    needs the final gates (``place_run``).

    A staged worker already owns an execution cell. Its children and tests
    have no dispatch authority, even if they can see an inventory.
    """
    from molt.host_capacity import HOST_WORK_HELD_ENV

    if os.environ.get(HOST_WORK_HELD_ENV) or "PYTEST_CURRENT_TEST" in os.environ:
        return None
    hosts = _pin_hosts(_inventory_path(repo))
    candidates = [h for h in hosts if purpose in h.gate_purposes]
    if any(
        h.custody_root and _REPO_ROOT.is_relative_to(h.custody_root) for h in candidates
    ):
        return None
    if not candidates:
        return None
    from molt.uv_environment import pinned_python

    pin = pinned_python(repo)
    return tuple(dict.fromkeys(host.identity(pin) for host in candidates))


@dataclass(frozen=True)
class FarmState:
    free_bytes: int
    cpus: int
    load_milli: int
    memory_bytes: int
    available_bytes: int
    busy_slots: tuple[int, ...]
    queued: int
    holders: tuple[FarmPurpose | None, ...] = ()
    leases: tuple[Lease, ...] = ()
    used_bytes: int = 0
    integration_holder: str | None = None
    enforcement: MemoryEnforcement = MemoryEnforcement.GUARD

    def budget(self) -> HostBudget:
        from molt.host_capacity import HostBudget, reserve_bytes

        reserve = reserve_bytes(self.memory_bytes)
        return HostBudget(
            self.cpus,
            max(0, self.memory_bytes - reserve),
            max(0, self.available_bytes - reserve),
            self.enforcement,
        )

    def fits_comparison(self, minimum: int) -> bool:
        """Simulate both arms at their largest one-worker phase, including live peers."""
        from molt.host_capacity import Demand, HostWorkClass, Lease, admit

        # One projection charges both arms against the same free-memory
        # sample. Two successive probes would count that sample twice.
        demand = Demand(2, max(1, minimum), minimum_cpus=1)
        grant = admit(self.budget(), demand, self.leases, work=HostWorkClass.TRY_RUN)
        return isinstance(grant, Lease) and grant.cpus == 2

    def idle(self) -> FarmState:
        """This host with every holder gone: what it can ever offer a run."""
        return replace(
            self, available_bytes=self.memory_bytes, busy_slots=(), leases=()
        )

    def protects_postsubmit(self) -> bool:
        # A live run can outlast the inventory that placed it. Only a
        # descriptor-bound purpose excludes post-submit on an occupied slot.
        return FarmPurpose.POSTSUBMIT in self.holders or None in self.holders


def farm_state(host: Host) -> FarmState:
    """One bounded round trip. Probe only the inventory locks and live tickets."""
    from tools import cross_run, trunk_loop

    from molt.host_capacity import LANDING_LOCK, Lease, development_grants

    work = trunk_loop.farm_work_dir(host)
    grants = development_grants(work)
    locks = trunk_loop.worker_slot_locks(host)
    script = (
        "set -- "
        + shlex.join(
            [
                host.remote_dir,
                str(grants),
                trunk_loop.POSTSUBMIT_RUN_LOCK,
                str(work / LANDING_LOCK),
                trunk_loop.PRECHECK_RUN_LOCK,
                *map(str, locks),
            ]
        )
        + """
set -eu
stage=$1
grants=$2
postsubmit=$stage/$3
integration=$4
precheck=$stage/$5
shift 5
df -B1 --output=avail,used "$stage" | tail -1
nproc
awk '{print int($1 * 1000)}' /proc/loadavg
awk '/^MemTotal:/ {total=$2} /^MemAvailable:/ {free=$2} END {print total, free}' /proc/meminfo
i=0
for f do
  if test -f "$f" && ! flock -n "$f" true; then
    holder=
    if read -r intent pid fd extra < "$f" && test -z "$extra"; then
      case "$pid:$fd" in
        *[!0-9:]*|:*|*:|*:*:*) ;;
        *) if test "$f" -ef "/proc/$pid/fd/$fd"; then holder=$intent; fi ;;
      esac
    fi
    echo "busy $i $holder"
  fi
  i=$((i+1))
done
if test -f "$postsubmit" && ! flock -n "$postsubmit" true; then echo postsubmit; fi
if test -f "$precheck" && ! flock -n "$precheck" true; then echo precheck; fi
if test -f "$integration"; then
  (
    flock -n 9 && exit 0
    holder=
    IFS= read -r holder < "${integration%.lock}.holder" || :
    echo "integration ${holder:-$integration}"
  ) 9<"$integration" || test ! -e "$integration"
fi
for f in "$stage"/trunk-worker.queue/*.ticket; do
  test -f "$f" || continue
  (flock -n 9 || echo queued) 9<"$f" || test ! -e "$f"
done
for f in "$grants"/*.grant; do
  test -f "$f" || continue
  (
    flock -n 9 && exit 0
    row=$(cat "${f%.grant}.json") || exit 1
    # molt.lease_cgroup.used_bytes, for a grant that the kernel holds.
    group=$(printf %s "$row" | sed -n 's/.*"cgroup": "\\([^"]*\\)".*/\\1/p')
    used=0
    if test -n "$group"; then
      used=$(cat "$group/memory.current" "$group/memory.stat" 2>/dev/null | awk '
        NR == 1 {used = $1}
        $1 == "inactive_file" || $1 == "active_file" || $1 == "slab_reclaimable" {used -= $2}
        END {if (used < 0) used = 0; printf "%.0f", used}')
    fi
    echo "lease $used $row"
  ) 9<"$f" || test ! -e "$f"
done
"""
    )
    transport = cross_run.SSHTransport(host)
    out = transport.shell_command(script, timeout=REACHABILITY_TIMEOUT_S)
    disk, cpus, load, memory, *activity = out.splitlines()
    free, used = map(int, disk.split())
    total, available = map(int, memory.split())
    if int(cpus) < 1 or total < 1 or available < 0 or min(free, used) < 0:
        raise ValueError(f"{host.name}: invalid farm resource observation")
    held = [row.split() for row in activity if row.startswith("busy ")]
    busy = tuple(int(row[1]) for row in held)
    leases = tuple(
        Lease.from_grant(json.loads(grant), int(used))
        for _, used, grant in (
            row.split(" ", 2) for row in activity if row.startswith("lease ")
        )
    )
    integration = next(
        (
            row.removeprefix("integration ")
            for row in activity
            if row.startswith("integration ")
        ),
        None,
    )
    services = tuple(
        purpose
        for purpose in (FarmPurpose.POSTSUBMIT, FarmPurpose.PRECHECK)
        if purpose.value in activity
    )
    expected = (
        int(integration is not None)
        + len(busy)
        + activity.count("queued")
        + len(services)
        + len(leases)
    )
    if any(i not in range(len(locks)) for i in busy) or len(activity) != expected:
        raise ValueError(f"{host.name}: malformed worker lock observation")
    return FarmState(
        free,
        int(cpus),
        int(load),
        total * 1024,
        available * 1024,
        busy,
        activity.count("queued"),
        tuple(FarmPurpose(row[2]) if len(row) == 3 else None for row in held)
        + services,
        leases,
        used,
        integration,
        host.memory_enforcement,
    )


def placement_score(
    host: Host,
    state: FarmState,
    *,
    numbered: bool,
    purpose: FarmPurpose,
    floor: int,
    scratch: int,
    memory: int,
    cpus: int,
    comparison: bool,
    widest: Demand,
    declared: int = 0,
) -> tuple[int, ...]:
    """Prefer a host that can overlap both arms of a ``comparison``, then
    immediate admission, then less contention. Name breaks ties. ``declared``
    is the part of ``memory`` that no job starts below."""
    from molt.host_capacity import Demand, HostWorkClass, Refusal, admit

    occupied = len(state.busy_slots) if numbered else 0
    queued = state.queued if numbered else 0
    blocked = int(occupied >= host.max_workers or queued > 0)
    wait_integration = int(purpose.integration and state.integration_holder is not None)
    short = int(state.free_bytes < floor)
    budget = state.budget()
    # The largest minimum is the phase every viable host must admit.
    # Where the kernel holds each grant, a try beside other work gets its
    # whole demand or waits, so its widest batch decides.
    phase = (
        widest
        if state.enforcement is MemoryEnforcement.CGROUP
        and purpose.work_class is HostWorkClass.TRY_RUN
        else Demand(1, max(1, memory), declared_floor_bytes=declared)
    )
    grant = (
        admit(budget, phase, state.leases, work=purpose.work_class) if memory else None
    )
    # A service owns its workspace before the first gate publishes a lease.
    # Do not pin a pair to a host whose other slot already excludes it. A
    # kernel-held grant excludes no class.
    pressure = isinstance(grant, Refusal) or (
        not purpose.integration
        and state.enforcement is MemoryEnforcement.GUARD
        and any(
            purpose.work_class.conflicts_with(peer.work_class if peer else None)
            for peer in state.holders
        )
    )
    # A holder ends. A host too small for both arms stays too small, and runs
    # the base after the candidate inside one budget.
    serial = comparison and not (
        host.max_workers >= 2 and state.idle().fits_comparison(memory)
    )
    # Compare occupied fractions in thousandths. A large build can fit
    # both hosts yet leave too little room for its parallel reader phases.
    # The lease already accounts for the lesser of free and uncommitted RAM.
    cpu_load = max(state.load_milli, 1000 * sum(lease.cpus for lease in state.leases))
    cpu_share = (cpu_load + 1000 * cpus) // state.cpus
    memory_share = 0
    if grant is not None and not isinstance(grant, Refusal):
        free = budget.free_memory(state.leases)
        assert free is not None and budget.memory_bytes
        memory_share = (
            1000
            * (budget.memory_bytes - free + grant.memory_bytes)
            // budget.memory_bytes
        )
    return (
        short,
        int(state.free_bytes < floor + scratch),
        int(serial),
        int(pressure),
        blocked,
        wait_integration,
        queued,
        occupied,
        max(cpu_share, memory_share),
        cpu_share,
    )


class FarmHeld(GateStopped):
    """Every eligible host refused only because a run holds it: the refusal
    ends when that run ends, so the client may wait (``place_when_free``)."""


FARM_HOLDER_POLL_SECONDS = 30
# A short network break must not pass as an absent host.
SILENCE_CONFIRM_SECONDS = 5


def silent_hosts(
    repo: Path,
    purpose: FarmPurpose,
    gates: Sequence[SelectedGate],
    *,
    config: GateConfig,
    sleep: Callable[[float], None] = time.sleep,
) -> tuple[str, ...]:
    """The hosts whose cells admit ``gates``, when no such host answers.

    Silence is two probes, some seconds apart, that reach no machine. A host
    that answers late, refuses or fails its probe is not silent: placement
    judges it."""
    from molt.uv_environment import pinned_python
    from tools.cross_run import HostSilent

    pin = pinned_python(repo)
    hosts = [
        host
        for host in _pinned_hosts(_inventory_path(repo))
        if purpose in host.gate_purposes
        and not config.refused(host.identity(pin), gates)
    ]
    for host in hosts:
        for pause in (0, SILENCE_CONFIRM_SECONDS):
            if pause:
                sleep(pause)
            try:
                farm_state(host)
            except HostSilent:
                continue
            except (OSError, RuntimeError, ValueError, subprocess.SubprocessError):
                return ()
            return ()
    return tuple(host.name for host in hosts)


def place_when_free(
    repo: Path,
    purpose: FarmPurpose,
    gates: Sequence[SelectedGate],
    *,
    config: GateConfig,
    limit: RunLimit = RunLimit(),
    clock: Callable[[], float] = time.monotonic,
    sleep: Callable[[float], None] = time.sleep,
    replay_host: str | None = None,
    comparison: bool = False,
) -> tuple[str, dict]:
    """Queue a try run at its executor, including a same-cell replay.

    A busy eligible host is a placement, not a refusal. Waiting here would
    hide the try run from the worker queue while later products take slots.
    """

    def place() -> tuple[str, dict]:
        return place_run(
            repo,
            purpose,
            gates,
            config=config,
            replay_host=replay_host,
            comparison=comparison,
        )

    if purpose is FarmPurpose.PRECHECK:
        if limit.stopped():
            raise RemoteGateSuperseded("controller stopped farm admission")
        return place()
    return wait_for_holder(
        place, purpose=purpose, limit=limit, clock=clock, sleep=sleep
    )


_Result = TypeVar("_Result")


def wait_for_holder(
    admit: Callable[[], _Result],
    *,
    purpose: FarmPurpose,
    limit: RunLimit = RunLimit(),
    clock: Callable[[], float] = time.monotonic,
    sleep: Callable[[float], None] = time.sleep,
) -> _Result:
    """Retry only a live holder, never a shortfall or invalid reservation.

    A try's clock bounds its wait and gives the try its typed end. A client
    without a clock waits as long, and then gets the holder's refusal. The
    queue's batch holds the integration lock, so it waits less."""
    from molt.disk_capacity import BuildVolumeHeld
    from tools.linux_vm import lock_holders

    notice = clock()
    bound = LOCK_HOLDER_WAIT_S if purpose.integration else WORKER_SLOT_WAIT_S
    deadline = math.inf if limit.arm else notice + bound
    while True:
        if limit.stopped():
            raise RemoteGateSuperseded("controller stopped farm admission")
        try:
            return admit()
        except (FarmHeld, BuildVolumeHeld) as held:
            now = clock()
            if now >= deadline:
                raise
            if now >= notice:
                holder = (
                    f"{held.message} ({lock_holders(held.lock)})"
                    if isinstance(held, BuildVolumeHeld)
                    else str(held)
                )
                print(f"farm: waiting for {holder}", flush=True)
                limit.report(TryPhase.WAITING, holder)
                notice = now + 60
            remaining = deadline - clock()
            if remaining <= 0:
                raise
            sleep(limit.remaining(min(FARM_HOLDER_POLL_SECONDS, remaining)))


def _farm_receipts(repo: Path, host: str, run: str = "*") -> Iterator[Path]:
    """The heavy receipts of ``host``: one for each run, or with ``*/*`` one
    for each batch after a run's first."""
    from molt.dx import artifact_root

    return (artifact_root(repo) / "evidence" / "trunk-loop").glob(
        f"*/{host}/landing/{run}/proof.heavy.json"
    )


def _farm_history(repo: Path, host: str, commit: str) -> GateHistory:
    from tools.molt_dev_gates import recorded_gate_history

    return recorded_gate_history(_farm_receipts(repo, host), commit=commit)


def _observations(
    repo: Path,
    gates: Sequence[SelectedGate],
    purpose: FarmPurpose,
    history: GateHistory,
) -> tuple[GateObservation | None, ...]:
    from tools.molt_dev_gates import gate_resource_key

    mode = landing_mode(purpose)
    return tuple(
        history.resources.get(gate_resource_key(gate, repo=repo, mode=mode))
        for gate in gates
    )


def _farm_passes(
    repo: Path, host: str, gates: Sequence[SelectedGate]
) -> tuple[int | None, ...]:
    """The least peak of each post-submit gate's passes on the farm ``host``."""
    from itertools import chain

    from molt.dx import artifact_root
    from tools.molt_dev_gates import passed_peaks

    root = artifact_root(repo) / "evidence" / "trunk-loop"
    runs = f"*/{host}/landing/*"
    found = passed_peaks(
        gates,
        chain(
            root.glob(f"{runs}/proof*.heavy.json"),
            root.glob(f"{runs}/postsubmit-rest-*/proof*.heavy.json"),
        ),
        repo=repo,
        mode=landing_mode(FarmPurpose.POSTSUBMIT),
    )
    return tuple(found.get(gate) for gate in gates)


def postsubmit_fit(
    repo: Path, commit: str, gate: SelectedGate, host: str | None
) -> tuple[int, int | None]:
    """The two facts behind a ``NotRun``, read again: the least memory of
    ``gate`` now, and what the post-submit class of ``host`` holds now."""
    from molt.host_capacity import HostBudget
    from tools.molt_dev_gates import _gate_work_demand, postsubmit_class

    if host is None:
        budget, seen = HostBudget.observe(), None
    else:
        (farm,) = (h for h in _pinned_hosts(_inventory_path(repo)) if h.name == host)
        budget = farm_state(farm).budget()
        (seen,) = _observations(
            repo, [gate], FarmPurpose.POSTSUBMIT, _farm_history(repo, host, commit)
        )
    held = postsubmit_class(budget).memory_bytes
    demand = _gate_work_demand(gate, repo, 1, seen, class_bytes=held)
    return demand.memory_for(1), held


def place_run(
    repo: Path,
    purpose: FarmPurpose,
    gates: Sequence[SelectedGate],
    *,
    config: GateConfig,
    replay_host: str | None = None,
    comparison: bool = False,
) -> tuple[str, dict]:
    """Choose the host for ``gates``: among the hosts ``purpose`` allows that
    admit every gate of the share by full executor identity (a host that
    refuses one gate's cells never takes the share), the best by live
    resources. ``comparison`` says a base replay of the share will run beside
    it. The caller removes the gates no host admits with the rest
    (``GateConfig.whole_share``)."""
    from concurrent.futures import ThreadPoolExecutor
    from molt.disk_capacity import (
        BuildVolume,
        DiskCapacityError,
        minimum_headroom_bytes,
        scratch_budget_bytes,
    )
    from tools.molt_dev_gates import (
        _gate_work_demand,
        farm_worker_limit,
        postsubmit_class,
        recorded_gate_work,
        session_limit,
        shared_batch,
        widest_batch,
    )
    from molt.dx import artifact_root
    from tools.proof_plan import CargoTargetAccess
    from tools.trunk_loop import (
        FarmDemand,
        exact_commit,
        WslShortfall,
        lima_slot_pool,
        require_wsl_headroom,
    )

    commit = (
        exact_commit("HEAD", repo)
        if any(g.cargo_target_access is CargoTargetAccess.SHARED_CHILD for g in gates)
        else ""
    )
    demand = FarmDemand.from_gates(gates)
    scratch = scratch_budget_bytes({})
    build_floor = minimum_headroom_bytes({})
    floor = build_floor if demand.builds else scratch
    # Temporary outputs share the guest volume with Cargo. Preserve the
    # floor for the next child. A target-free run already budgets scratch.
    from molt.uv_environment import pinned_python

    pin = pinned_python(repo)
    facts: dict[str, dict] = {}
    candidates = []
    for h in _pinned_hosts(_inventory_path(repo)):
        if purpose not in h.gate_purposes or (
            replay_host is not None and h.name != replay_host
        ):
            continue
        if refused := config.refused(h.identity(pin), gates):
            facts[h.name] = {
                "refused": f"{h.identity(pin)} admits no cell of "
                f"{len(refused)} gate(s): "
                + "; ".join(
                    f"{display(gate.command)} ({', '.join(gate.cells)})"
                    for gate in refused
                )
            }
            continue
        candidates.append(h)
    if replay_host is not None and not candidates:
        raise DriverError(
            f"base replay host {replay_host} is no longer eligible: {facts}"
        )
    scores = []
    with ThreadPoolExecutor(max_workers=max(1, len(candidates))) as executor:
        probes = [(h, executor.submit(farm_state, h)) for h in candidates]
        for host, probe in probes:
            try:
                state = probe.result()
            except (
                OSError,
                RuntimeError,
                ValueError,
                subprocess.SubprocessError,
            ) as exc:
                verdict = (
                    GateVerdict.REFUSED
                    if isinstance(exc, ValueError)
                    else GateVerdict.UNREACHED
                )
                facts[host.name] = {verdict: str(exc)}
                continue
            # Reclamation has its own command-free admission. A build cannot
            # count bytes that the collector has not actually returned.
            if demand.builds and state.free_bytes < floor:
                facts[host.name] = dict(
                    asdict(state),
                    refused="guest below build floor",
                    below_floor=True,
                )
                continue
            observed: tuple[GateObservation | None, ...] = (None,) * len(gates)
            if gates and demand.builds:
                observed = _observations(
                    repo, gates, purpose, _farm_history(repo, host.name, commit)
                )
                demand = FarmDemand.from_gates(
                    gates,
                    [item.build_growth_bytes if item else None for item in observed],
                    sessions=session_limit(config.resource_limits, len(gates)),
                )
            growth = demand.backing_bytes(host)
            transient = growth + scratch if demand.builds else 0
            if purpose in (FarmPurpose.EXEC, FarmPurpose.MEASUREMENT):
                if state.protects_postsubmit():
                    facts[host.name] = dict(
                        asdict(state),
                        refused="postsubmit active or holder unknown",
                        held=True,
                    )
                    continue
            backing = None
            if host.lima_vm is not None:
                try:
                    volume = BuildVolume.at(host.lima_dir)
                    probe = volume.lima_room(
                        host.lima_dir,
                        growth,
                        kind=demand.storage_kind,
                        pool=lima_slot_pool(
                            volume,
                            artifact_root(repo) / "evidence" / "trunk-loop",
                            host,
                            demand,
                        ),
                    ).probes[0]
                except DiskCapacityError as exc:
                    if not exc.rejected:
                        facts[host.name] = {"refused": str(exc)}
                        continue
                    probe = exc.rejected[0]
                if probe.available_bytes is None:
                    facts[host.name] = {"refused": str(probe.error)}
                    continue
                backing = probe.available_bytes - probe.required_bytes
            if host.wsl_distribution:
                try:
                    require_wsl_headroom(host, state.used_bytes, growth)
                except WslShortfall:
                    assert host.wsl_disk_gb is not None
                    backing = host.wsl_disk_gb * 1024**3 - state.used_bytes - growth
            # Peak minimum of independent phases. Actual groups size to
            # the live worker lease, including the pytest worker limit.
            budget = state.budget()
            if purpose is FarmPurpose.POSTSUBMIT:
                budget = postsubmit_class(budget)
            work = [
                _gate_work_demand(g, repo, 1, seen, class_bytes=budget.memory_bytes)
                for g, seen in zip(gates, observed, strict=True)
            ]
            memory = max((w.memory_for(1) for w in work), default=0)
            declared = max((w.declared_floor_bytes for w in work), default=0)
            cpus = max((w.cpus for w in work), default=1)
            stated = purpose.batch_cpus(host.batch_cpus)
            limit = farm_worker_limit(state.cpus, stated)
            # The farm host decides its differential jobs. The bound assumes
            # the most, whatever this controller's own host can read.
            demands = [
                _gate_work_demand(
                    g,
                    repo,
                    limit,
                    seen,
                    starvation_read=True,
                    class_bytes=budget.memory_bytes,
                )
                for g, seen in zip(gates, observed, strict=True)
            ]
            joined = None
            if stated is not None:
                joined = shared_batch(
                    [(i, g, d) for i, (g, d) in enumerate(zip(gates, demands))],
                    limit,
                    host_bytes=budget.memory_bytes,
                    sessions=session_limit(config.resource_limits, len(gates)),
                    work=recorded_gate_work(
                        gates, _farm_receipts(repo, host.name, "*/*"), repo=repo
                    ),
                )
            widest = widest_batch(demands, limit, budget, joined and joined[1])
            try:
                score = placement_score(
                    host,
                    state,
                    numbered=demand.shared or purpose is FarmPurpose.PRECHECK,
                    purpose=purpose,
                    floor=floor,
                    scratch=transient,
                    memory=memory,
                    cpus=cpus,
                    comparison=comparison,
                    widest=widest,
                    declared=declared,
                )
            except ValueError as exc:
                facts[host.name] = dict(asdict(state), refused=str(exc))
                continue
            if backing is not None and backing < 0:
                score = (1, *score[1:])
            facts[host.name] = dict(
                asdict(state),
                backing_margin=backing,
                minimum_memory=memory,
                declared_memory=declared,
                widest_batch=widest.record(),
                parallel_comparison=(
                    purpose is FarmPurpose.PRECHECK
                    and host.max_workers - len(state.busy_slots) >= 2
                    and state.fits_comparison(memory)
                ),
                minimum_cpus=cpus,
                growth_bytes=growth,
                reclaim_first=bool(score[0]),
                guest_margin_after_scratch=state.free_bytes - floor - transient,
                serial_comparison=bool(score[2]),
                wait_resources=bool(score[3]),
                wait_target=bool(score[4]),
                wait_integration=bool(score[5]),
                score=score,
            )
            scores.append((score, host.name))
    report = dict(
        purpose=purpose.value,
        rank=purpose.slot_rank,
        target=demand.access.value,
        floor_bytes=floor,
        candidates=facts,
    )
    if not scores:
        eligible = [fact for fact in facts.values() if not fact.get("below_floor")]
        held = bool(eligible) and all(fact.get("held") for fact in eligible)
        raise (FarmHeld if held else DriverError)(
            f"farm: no reachable eligible execution host: {json.dumps(report, sort_keys=True)}"
        )
    _, selected = min(scores)
    report["selected"] = selected
    print(f"farm placement: {json.dumps(report, sort_keys=True)}", flush=True)
    return selected, report


def gate_records(gates) -> list[dict]:
    # JSON's closed wire form; tuples and enum values have one spelling.
    records = [gate.record() for gate in gates]
    for record in records:
        if record["backend_profile"] is None:
            del record["backend_profile"]
    return json.loads(json.dumps(records))


def decode_gates(records: list[dict]) -> tuple[SelectedGate, ...]:
    # The publishing controller may predate per-gate overrides. Absence
    # means the landing mode supplies the profile at execution. Preserve
    # the original request bytes for admission, including explicit overrides.
    return tuple(
        SelectedGate.from_record({"backend_profile": None, **record})
        for record in records
    )


def landing_mode(purpose: FarmPurpose) -> LandingMode:
    """The gate mode a farm run of ``purpose`` executes."""
    return (
        LandingMode.POSTSUBMIT
        if purpose is FarmPurpose.POSTSUBMIT
        else LandingMode.PRESUBMIT
    )


def landing_request(
    commit: str,
    tree: str,
    gates: Sequence[SelectedGate],
    *,
    config: GateConfig,
    keep_going: bool,
    purpose: FarmPurpose,
    gate_resources: Sequence[GateObservation | None] = (),
    gate_passes: Sequence[int | None] = (),
    gate_work: Mapping[SelectedGate, float] | None = None,
    base_replay: bool = False,
) -> dict[str, object]:
    """The selected gates of one exact commit, as the landing executor reads them.

    ``toolchains`` is the set the remote admission fingerprints (each gate's
    toolchain closure), the one rule both sides share. ``keep_going``
    runs independent gates after a failure, so one run reports all failures.
    """
    from tools.molt_dev_gates import session_limit

    request: dict[str, object] = {
        "commit": commit,
        "tree": tree,
        "gates": gate_records(gates),
        "toolchains": list(config.admitted_toolchain_names(gates)),
        "keep_going": keep_going,
        "purpose": purpose.value,
        "sessions": session_limit(config.resource_limits, len(gates)),
    }
    if gate_work:
        request["gate_work"] = [gate_work.get(gate) for gate in gates]
    if base_replay:
        if purpose is not FarmPurpose.PRECHECK or not keep_going:
            raise DriverError("base replay requires a complete precheck")
        request["base_replay"] = True
    if any(gate_resources):
        if len(gate_resources) != len(gates):
            raise DriverError("gate observations require the ordered selection")
        request["gate_resources"] = [
            asdict(item) if item else None for item in gate_resources
        ]
    if any(gate_passes):
        if len(gate_passes) != len(gates):
            raise DriverError("gate passes require the ordered selection")
        request["gate_passes"] = list(gate_passes)
    return request


def request_digest(request: dict) -> str:
    return hashlib.sha256(
        json.dumps(request, sort_keys=True, separators=(",", ":")).encode()
    ).hexdigest()


class CollectedLanding(TypedDict):
    run_id: str
    host: dict
    controller_commit: str
    request: dict
    receipt: dict


def _find_collected_landing(root: Path) -> CollectedLanding | None:
    """Find a candidate in the existing evidence for this commit and host."""
    from tools.trunk_loop import (
        RunState,
        TerminalStatus,
        _result_zip,
        archive_restore_lease,
        read_run,
        verified_collected_archive,
    )

    for path in sorted((root / "runs").glob("*/run.json"), reverse=True):
        try:
            run = read_run(path)
            prior = run.get("landing")
            terminal = run.get("terminal", {})
            if (
                run["state"] is not RunState.COLLECTED
                or terminal.get("status") != TerminalStatus.SUCCESS
                or terminal.get("commit") != run.get("commit")
                or terminal.get("run_id") != path.parent.name
                or prior is None
                or prior.get("purpose") != FarmPurpose.LANDING
            ):
                continue
            with archive_restore_lease(root):
                archive = verified_collected_archive(path, terminal)
                with _result_zip(archive, "r") as retained:
                    receipt = json.loads(retained.read("landing/receipt.json"))
            return CollectedLanding(
                run_id=path.parent.name,
                host=run["host"],
                controller_commit=run["controller_commit"],
                request=prior,
                receipt=receipt,
            )
        except (
            OSError,
            ValueError,
            KeyError,
            AttributeError,
            TypeError,
            BadZipFile,
            subprocess.SubprocessError,
        ):
            continue
    return None


def _landing_passes(
    record: dict,
    gates: Sequence[SelectedGate],
    *,
    config: GateConfig,
    runtime: GateRuntime,
) -> set[SelectedGate]:
    """Check collected passes against this worker's admitted gate inputs."""
    from tools.molt_dev_gates import (
        gate_dependency_closure,
        gate_runs_pytest,
        shared_cargo_target,
    )
    from tools.trunk_loop import TerminalStatus

    request = record["landing"]
    evidence: CollectedLanding | None = request.get("collected_landing")
    if evidence is None or request["purpose"] != FarmPurpose.POSTSUBMIT:
        return set()
    try:
        prior, receipt = evidence["request"], evidence["receipt"]
        if (
            prior["purpose"] != FarmPurpose.LANDING
            or prior["commit"] != request["commit"]
            or prior["tree"] != request["tree"]
            or evidence["host"] != record["host"]
            or evidence["controller_commit"] != record["controller_commit"]
            or receipt.get("status") != TerminalStatus.SUCCESS
        ):
            return set()
        admit_result(receipt, prior, config=config)
        old_gates = decode_gates(prior["gates"])
    except (DriverError, KeyError, TypeError, ValueError, AttributeError):
        return set()

    matches = set()
    current = set(gates)
    old_tools = receipt["toolchains"]
    for ordinal in receipt["passed"]:
        gate = old_gates[ordinal]
        # Profile-bearing gates need the release run. Pytest keeps its own
        # attempt and JUnit custody until those artifacts are joined as well.
        if (
            gate not in current
            or runtime.backend_cargo_profile(gate) is not None
            or gate_runs_pytest(gate, repo=runtime.repo)
        ):
            continue
        names = config.admitted_toolchain_names([gate])
        if names and all(
            isinstance(old_tools.get(name), dict)
            and old_tools[name].get("identity_sha256")
            and old_tools[name] == runtime.toolchains.get(name)
            for name in names
        ):
            matches.add(gate)

    needed = gate_dependency_closure(
        gates,
        current - matches,
        repo=runtime.repo,
        target=lambda ordinal, gate: shared_cargo_target(ordinal, gate, runtime),
    )
    return matches.difference(needed)


def admit_result(receipt: dict, request: dict, *, config: GateConfig) -> None:
    expected = {
        "schema": SCHEMA,
        "source_commit": request["commit"],
        "source_tree": request["tree"],
        "request_sha256": request_digest(request),
    }
    if any(receipt.get(key) != value for key, value in expected.items()):
        raise DriverError(
            "remote landing receipt has different source, tree or gate selection"
        )
    from tools.trunk_loop import TerminalStatus

    try:
        status = TerminalStatus(receipt.get("status"))
    except ValueError as exc:
        raise DriverError(
            f"remote landing receipt has an unknown status: {receipt.get('status')!r}"
        ) from exc
    if status is TerminalStatus.INFRASTRUCTURE:
        raise GateStopped(
            f"remote landing infrastructure stopped: {receipt.get('error')}"
        )
    if receipt.get("source_tree_state") != SourceTreeState.CLEAN:
        raise DriverError("remote landing receipt does not bind a clean source tree")
    if status is TerminalStatus.FAILURE and not request["keep_going"]:
        raise CandidateFailure(f"remote landing gate failed: {receipt.get('error')}")
    passed = receipt.get("passed")
    deferred = receipt.get("deferred", [])
    reused = receipt.get("reused", [])
    selected = set(range(len(request["gates"])))
    if not isinstance(deferred, list) or not set(deferred) <= selected:
        raise DriverError("remote landing receipt defers gates it was not sent")
    if not isinstance(passed, list) or not set(passed) <= selected - set(deferred):
        raise DriverError("remote landing receipt names gates it was not sent")
    not_run = [item["gate"] for item in receipt.get("not_run", [])]
    if (
        (not_run and status is TerminalStatus.SUCCESS)
        or (not not_run and status is TerminalStatus.UNPROVEN)
        or (not_run and request["purpose"] != FarmPurpose.POSTSUBMIT)
        or not set(not_run) <= selected - set(deferred) - set(passed)
    ):
        raise DriverError(
            "remote landing receipt does not account for the gates it did not run"
        )
    if not isinstance(reused, list) or (
        reused
        and (
            request.get("purpose") != FarmPurpose.POSTSUBMIT
            or "collected_landing" not in request
            or not set(reused) <= set(passed)
            or len(reused) != len(set(reused))
        )
    ):
        raise DriverError("remote landing receipt has invalid reused passes")
    complete = status is not TerminalStatus.FAILURE
    if complete and sorted([*passed, *deferred, *not_run]) != sorted(selected):
        raise DriverError("remote landing receipt omits selected gates")
    # The host fingerprints the closure of the gates it ran, and defers a gate
    # only when that gate's closure holds a toolchain the host refused. A
    # deferred gate's closure therefore never reaches the receipt: comparing
    # against the whole request's closure would refuse every deferral.
    gates = decode_gates(request["gates"])
    ran = [gate for ordinal, gate in enumerate(gates) if ordinal not in deferred]
    refused = set(receipt.get("refused_toolchains", {}))
    if not refused <= set(request["toolchains"]):
        raise DriverError("remote landing receipt refuses toolchains it was not sent")
    for ordinal, gate in enumerate(gates):
        if bool(refused & set(config.admitted_toolchain_names([gate]))) != (
            ordinal in deferred
        ):
            raise DriverError(
                "remote landing receipt defers gates other than the refused ones"
            )
    if not isinstance(receipt.get("toolchains"), dict) or set(
        receipt["toolchains"]
    ) != set(config.admitted_toolchain_names(ran)):
        raise DriverError("remote landing receipt omits admitted toolchains")
    # `passed` owns outcomes. Timings are evidence: a gate with a collection
    # pass records one timing for it and one for the gate, so a run that
    # passed holds at least one per gate it ran.
    if not isinstance(receipt.get("seconds"), list) or (
        complete
        and len(receipt["seconds"])
        < len(request["gates"]) - len(deferred) - len(reused) - len(not_run)
    ):
        raise DriverError("remote landing receipt omits gate timings")


def _report_large_stream(path: Path) -> None:
    """Preview oversized EXEC streams from the full collected evidence."""
    limit = 256 * 1024
    size = path.stat().st_size
    if size <= limit:
        return
    half = limit // 2
    with path.open("rb") as stream:
        head = stream.read(half)
        stream.seek(-half, os.SEEK_END)
        tail = stream.read(half)
    print(f"farm: full stream {path} ({size} bytes)")
    print(head.decode(errors="replace"))
    print(f"farm: dropped {size - limit} bytes from display, full stream {path}")
    print(tail.decode(errors="replace"))


def run_remote(
    repo: Path,
    commit: str,
    gates: Sequence[SelectedGate],
    *,
    config: GateConfig,
    purpose: FarmPurpose,
    expected_seconds: int | None = None,
    limit: RunLimit = RunLimit(),
) -> "RemoteRun":
    """Run ``gates`` on ``host``, stopping at the first failure; the result
    holds each gate's seconds, the collected ``gate-NNN`` logs in request
    order, and the gates the host deferred to the caller."""
    return _remote_run(
        repo,
        commit,
        gates,
        config=config,
        keep_going=False,
        purpose=purpose,
        expected_seconds=expected_seconds,
        limit=limit,
    )


class RemoteRun(NamedTuple):
    """One collected farm run: per-gate seconds, the directory holding each
    gate's ``gate-NNN`` logs and JUnit in request order, and the candidate
    failure a keep-going run reports instead of raising (``None`` when green)."""

    seconds: list[tuple[float, str]]
    logs: Path
    failure: str | None
    # Request indices of gates this host could not admit (a refused
    # toolchain); the caller runs them on its own host.
    deferred: tuple[int, ...] = ()
    # Request indices of gates that passed; a failed keep-going run names
    # the rest it ran as failed.
    passed: tuple[int, ...] = ()
    order: tuple[int, ...] = ()
    host: str | None = None
    # Postsubmit only: each gate that the host's class can never hold, by
    # request index.
    not_run: Mapping[int, NotRun] = MappingProxyType({})

    def log(self, ordinal: int) -> Path:
        """Locate a request's stream after scheduling and toolchain deferral."""
        from tools.molt_dev_gates import (
            gate_evidence_directories,
            last_gate_attempt_directory,
        )

        position = (self.order.index(ordinal) if self.order else ordinal) + 1
        name = f"gate-{position:03d}.stdout.log"
        for directory in reversed(gate_evidence_directories(self.logs)):
            if directory.name.startswith("attempt-"):
                continue
            path = last_gate_attempt_directory(directory, position) / name
            if path.is_file():
                return path
        raise DriverError(f"missing farm gate stream {self.logs / name}")


class RemoteGateSuperseded(DriverError):
    """The collector closed its superseded farm run by record."""


class RemoteGateCancelled(DriverError):
    """The collector closed its explicitly cancelled farm run by record."""


class RemoteGateClosureUnproven(DriverError):
    """A farm run is still in custody after postsubmit stopped waiting."""

    def __init__(self, record_path: Path, error: str):
        self.record_path = record_path
        super().__init__(f"{error}; unresolved run record {record_path}")


def run_remote_keep_going(
    repo: Path,
    commit: str,
    gates: Sequence[SelectedGate],
    *,
    config: GateConfig,
    purpose: FarmPurpose,
    limit: RunLimit = RunLimit(),
    base_replay: bool = False,
    replay_host: str | None = None,
) -> RemoteRun:
    """Run independent gates on ``host`` after a failure: a red run
    returns its logs and failure so the caller attributes every failing test."""
    return _remote_run(
        repo,
        commit,
        gates,
        config=config,
        keep_going=True,
        purpose=purpose,
        base_replay=base_replay,
        replay_host=replay_host,
        limit=limit,
    )


def _remote_run(
    repo: Path,
    commit: str,
    gates: Sequence[SelectedGate],
    *,
    config: GateConfig,
    keep_going: bool,
    purpose: FarmPurpose,
    expected_seconds: int | None = None,
    limit: RunLimit = RunLimit(),
    base_replay: bool = False,
    replay_host: str | None = None,
) -> RemoteRun:
    from molt.disk_capacity import DiskCapacityError

    host, placement = place_when_free(
        repo, purpose, gates, config=config, limit=limit, replay_host=replay_host
    )
    try:
        return _run_remote(
            repo,
            commit,
            gates,
            host=host,
            placement=placement,
            config=config,
            keep_going=keep_going,
            purpose=purpose,
            base_replay=base_replay,
            expected_seconds=expected_seconds,
            limit=limit,
        )
    except DiskCapacityError as exc:
        raise GateStopped(f"remote landing capacity refused on {host}: {exc}") from exc
    except DriverError:
        raise
    except (OSError, ValueError, RuntimeError, subprocess.SubprocessError) as exc:
        raise DriverError(
            f"remote landing infrastructure failed on {host}: {exc}"
        ) from exc


def _cancel_abandoned(record_path: Path, reason: str) -> bool:
    """Close a stopped collector's own run and report whether it can retire."""
    from tools import trunk_loop

    try:
        state = trunk_loop.read_run(record_path)["state"]
        if state is trunk_loop.RunState.LAUNCHED:
            state = trunk_loop.cancel(record_path, reason=reason)
        return state in {
            trunk_loop.RunState.CANCELLED,
            trunk_loop.RunState.COLLECTED,
            trunk_loop.RunState.VANISHED,
        }
    except Exception as exc:  # noqa: BLE001 - reported; the caller re-raises
        print(f"farm: could not cancel {record_path}: {exc}", file=sys.stderr)
        return False


def terminal_exception(log: Path, *, include_exit: bool = False) -> str | None:
    """The final traceback cause, or the child's last diagnostic on plain exit.

    An exception group prints its members indented under ``+``; its
    traceback still ends with the group's own unindented line, which is the
    one returned.
    """
    try:
        with log.open("rb") as stream:
            # A landing log can contain a complete test run.
            stream.seek(max(0, stream.seek(0, os.SEEK_END) - 65536))
            lines = stream.read().decode("utf-8", errors="replace").splitlines()
    except FileNotFoundError:
        return None
    except OSError as exc:
        return f"worker log unreadable ({exc})"
    starts = [
        index
        for index, line in enumerate(lines)
        if line.startswith(
            ("Traceback (most recent call last):", "Exception Group Traceback")
        )
        or line.lstrip().startswith("+ Exception Group Traceback")
    ]
    if not starts:
        if include_exit:
            return next((line[:1024] for line in reversed(lines) if line.strip()), None)
        return None
    return next(
        (line for line in lines[starts[-1] + 1 :] if line and not line[0].isspace()),
        None,
    )


def reclaim_remote(repo: Path, host: str, *, reason: str, deficit: int = 0) -> None:
    """Use the staged controller without preparing a build on the full volume."""
    from tools import trunk_loop

    commit = trunk_loop.checked(["git", "-C", str(repo), "rev-parse", "HEAD^{commit}"])
    run = _run_remote(
        repo,
        commit,
        (),
        host=host,
        config=GateConfig.load(repo / "tools/proof_plan.toml"),
        purpose=FarmPurpose.EXEC,
        keep_going=False,
        reclaim_bytes=deficit,
        placement=dict(
            selected=host, reason=reason, reclaim_bytes=deficit, growth_bytes=0
        ),
    )
    print(f"farm: collection completed on {host}, logs: {run.logs}")


def farm_time(record: Mapping, collected: datetime) -> str:
    """Where the caller's wall time went in one run, from the record's events.

    The gate summary counts commands only. On 2026-12-25 two runs of 3 s each
    held a landing for nine minutes, and no line of its output said so.
    The middle two stamps are the host's clock, the others this machine's.
    """
    terminal = record["terminal"]
    events = (
        ("prepare", record["launch_attempted_at"]),
        ("launch, provision and slot", terminal["slot_acquired_at"]),
        ("run and archive", terminal["finished_at"]),
        ("collect", collected.isoformat()),
    )
    last = datetime.fromisoformat(record["created_at"])
    parts = []
    for name, stamp in events:
        # A run that ended before its slot has no stamp; its time joins the next.
        if stamp is not None:
            now = datetime.fromisoformat(stamp)
            parts.append(f"{name} {(now - last).total_seconds():.0f} s")
            last = now
    return "farm time: " + ", ".join(parts)


def _run_remote(
    repo: Path,
    commit: str,
    gates: Sequence[SelectedGate],
    *,
    host: str,
    config: GateConfig,
    keep_going: bool,
    purpose: FarmPurpose,
    expected_seconds: int | None = None,
    limit: RunLimit = RunLimit(),
    reclaim_bytes: int | None = None,
    placement: dict | None = None,
    base_replay: bool = False,
) -> RemoteRun:
    from molt.dx import artifact_root
    from tools import trunk_loop
    from tools.molt_dev_gates import (
        _local_command,
        cost_order,
        gate_cost_key,
        recorded_gate_history,
        recorded_gate_work,
    )

    inventory_path = _inventory_path(repo)
    inventory = _pinned_hosts(inventory_path)
    # The farm keeps no run history, so this Mac orders the request from the
    # host's collected receipts: cheap gates first, within each rule's order.
    # The farm keeps the order it is sent (an unseen gate counts as 0 s).
    history = _farm_history(repo, host, commit) if gates else recorded_gate_history(())
    costs = {
        gate: history.seconds.get(
            gate_cost_key(_local_command(0, gate, "", repo=repo).argv), 0.0
        )
        for gate in gates
    }
    order = [
        ordinal
        for ordinal, _gate in cost_order(list(enumerate(gates)), costs.__getitem__)
    ]
    gates = [gates[ordinal] for ordinal in order]
    gate_resources = _observations(repo, gates, purpose, history)
    tree = trunk_loop.checked(["git", "-C", str(repo), "rev-parse", commit + "^{tree}"])
    request = landing_request(
        commit,
        tree,
        gates,
        config=config,
        keep_going=keep_going,
        purpose=purpose,
        base_replay=base_replay,
        gate_resources=gate_resources,
        gate_passes=_farm_passes(repo, host, gates)
        if purpose is FarmPurpose.POSTSUBMIT
        else (),
        gate_work=recorded_gate_work(
            gates, _farm_receipts(repo, host, "*/*"), repo=repo
        ),
    )
    if reclaim_bytes is not None:
        request["reclaim_bytes"] = reclaim_bytes
        if not trunk_loop.reclaim_only(["landing"], request):
            raise DriverError("reclaim must be a command-free exec")
    collected_landing = None
    if purpose is FarmPurpose.POSTSUBMIT:
        evidence = artifact_root(repo) / "evidence" / "trunk-loop" / commit / host
        collected_landing = _find_collected_landing(evidence)
        if collected_landing is not None:
            request["collected_landing"] = collected_landing
    with contextlib.ExitStack() as owner:
        args = argparse.Namespace(
            inventory=inventory,
            inventory_path=inventory_path,
            owner=owner,
            limit=limit,
            placement=placement,
            host=host,
            commit=commit,
            cell=["landing"],
            expected_seconds=math.ceil(sum(costs[g] for g in gates))
            or expected_seconds,
        )
        record_path = trunk_loop.start(args, landing=request, repo=repo)
        try:
            rc = trunk_loop.collect(record_path, inventory=inventory, limit=limit)
        except trunk_loop.RunSuperseded as exc:
            # The collector's lease is released before it closes its own run.
            # A disconnected caller leaves the detached worker available to collect.
            if not _cancel_abandoned(record_path, str(exc)):
                raise RemoteGateClosureUnproven(record_path, str(exc)) from exc
            raise RemoteGateSuperseded(f"{exc}; record {record_path}") from exc
        except trunk_loop.WorkerVanished as exc:
            if purpose is FarmPurpose.POSTSUBMIT:
                raise GateStopped(f"{exc}; record {record_path}") from exc
            raise
        except trunk_loop.RunCancelled as exc:
            raise RemoteGateCancelled(f"{exc}; record {record_path}") from exc
        except (OSError, RuntimeError, ValueError, subprocess.SubprocessError) as exc:
            if purpose is FarmPurpose.POSTSUBMIT:
                raise RemoteGateClosureUnproven(
                    record_path, trunk_loop.failure_text(exc)
                ) from exc
            raise
    record = json.loads(record_path.read_text(encoding="utf-8"))
    if record.get("state") != "collected":
        raise DriverError(f"remote landing completion unknown: {record_path}")
    print(farm_time(record, datetime.now(UTC)), flush=True)
    result = record_path.parents[2] / "landing" / record["run_id"] / "receipt.json"
    if not result.is_file():
        # No receipt: the worker failed before the landing cell (provision,
        # capacity), or the cell itself crashed. The worker log every cell
        # carries holds the first; the cell's run.log, when present, the second.
        log = result.parent / "worker.log"
        run_log = result.parent / "run.log"
        raise GateStopped(
            "remote landing published no receipt: "
            + (
                terminal_exception(run_log, include_exit=True)
                or terminal_exception(log)
                or "no exception logged"
            )
            + f"; worker log {log}"
            + (f"; landing log {run_log}" if run_log.is_file() else "")
        )
    receipt = json.loads(result.read_text(encoding="utf-8"))
    if "error" in receipt:
        # The stage is eligible for retirement; point at the collected copy.
        sep = "\\" if trunk_loop.record_host(record).is_windows else "/"
        remote_output = record["stage"].rstrip("/\\") + sep + "landing"
        receipt["error"] = str(receipt["error"]).replace(
            remote_output, str(result.parent)
        )
    if purpose == FarmPurpose.EXEC:
        from tools.molt_dev_gates import gate_evidence_directories

        for directory in gate_evidence_directories(result.parent):
            for stream in directory.glob("gate-*.*.log"):
                if stream.name.endswith((".stdout.log", ".stderr.log")):
                    _report_large_stream(stream)
    admit_result(receipt, request, config=config)
    if collected_landing is not None and (reused := receipt.get("reused")):
        print(
            f"farm: reused {len(reused)} passes from landing {collected_landing['run_id']}"
        )
    failure = (
        str(receipt.get("error"))
        if receipt["status"] == trunk_loop.TerminalStatus.FAILURE.value
        else None
    )
    if bool(rc) != (receipt["status"] != trunk_loop.TerminalStatus.SUCCESS.value):
        raise DriverError(f"remote terminal and gate receipt disagree: {record_path}")
    # The verified result belongs to the admitted commit and tree.
    # Only the publisher needs to compare the live source with that commit.
    return RemoteRun(
        [(float(seconds), str(command)) for seconds, command in receipt["seconds"]],
        result.parent,
        failure,
        tuple(order[int(ordinal)] for ordinal in receipt.get("deferred", [])),
        tuple(order[int(ordinal)] for ordinal in receipt.get("passed", [])),
        tuple(order),
        host,
        {
            order[item["gate"]]: NotRun(
                **{**item, "gate": gates[item["gate"]]}, host=host
            )
            for item in receipt.get("not_run", [])
        },
    )


def _provision_admission(output: Path) -> dict:
    path = output.parent / "provision.json"
    if not path.is_file():
        return {}
    return json.loads(path.read_text(encoding="utf-8")).get("admission", {})


def _refused_toolchains(output: Path) -> frozenset[str]:
    """Toolchains this host's provisioning refused for the landing request."""
    return frozenset(_provision_admission(output).get("refused", {}))


def refused_reasons(output: Path) -> dict[str, str]:
    return dict(_provision_admission(output).get("refused", {}))


def landing_result(request: dict) -> dict:
    """Bind an undecided run before either worker or executor admission."""
    from tools.trunk_loop import TerminalStatus

    return {
        "schema": SCHEMA,
        "source_commit": request["commit"],
        "source_tree": request["tree"],
        "source_tree_state": SourceTreeState.UNKNOWN,
        "request_sha256": request_digest(request),
        "status": TerminalStatus.INFRASTRUCTURE,
        "passed": [],
        "seconds": [],
        "toolchains": {},
    }


def _replay_controller(record: dict) -> str | None:
    request = record["landing"]
    if not request.get("base_replay"):
        return None
    if (
        request["base_replay"] is not True
        or request["purpose"] != FarmPurpose.PRECHECK.value
        or request["keep_going"] is not True
    ):
        raise DriverError("base replay requires a complete precheck")
    return record["controller_commit"]


def execute(
    record: dict,
    output: Path,
    *,
    slot_fd: int | None = None,
    reservation: BatchReservation | None = None,
    ends_at: float | None = None,
    run_ends_at: float | None = None,
) -> int:
    from tools import molt_dev as drv, trunk_loop
    from tools.molt_dev_gates import (
        CancelReason,
        GateHandoverFailed,
        GatesNotRun,
        admit_selected_output_capacity,
        run_selected_gates,
    )
    from tools.proof_command_argv import staged_pytest_timing_directory
    from tools.trunk_loop import TerminalStatus
    from molt.dx import RunContext, bind_repo_src_pythonpath
    from molt.host_capacity import HostWorkClass, QueuePlace
    from molt.lease_cgroup import WorkerCgroup

    request = record["landing"]
    repo = Path(record["checkout"])
    git = drv.Git(repo)
    runtime = None
    reused: set[SelectedGate] = set()
    result = landing_result(request)
    seconds = result["seconds"]
    try:
        gates = decode_gates(request["gates"])
        drv._assert_integration_source(git, request["commit"])
        if git.rev_parse("HEAD^{tree}") != request["tree"]:
            raise DriverError("remote landing source tree differs")
        if trunk_loop.reclaim_only(record.get("cells", []), request):
            # The supervisor already ran the collector with the worker lock.
            # A maintenance request must never prepare or launch gates.
            if slot_fd is None:
                raise DriverError("reclaim requires the supervisor's slot")
            result.update(
                status=TerminalStatus.SUCCESS,
                source_tree_state=SourceTreeState.CLEAN,
                deferred=[],
            )
            trunk_loop.write_json(output / "receipt.json", result)
            return 0

        def recover_farm_capacity(environment: Mapping[str, str]) -> None:
            from molt.disk_capacity import reclaim_target_bytes

            trunk_loop.collect_farm_targets(
                trunk_loop.record_host(record),
                required_free_bytes=reclaim_target_bytes(environment),
                environ=environment,
                held_slot_fd=slot_fd,
            )

        if reservation is None and (
            slot_fd is not None or trunk_loop.FarmDemand.from_gates(gates).builds
        ):
            raise DriverError("farm worker did not reserve the selected batch")
        if reservation is not None:
            result["reserved_bytes"] = reservation.bytes
        measurements = request.get("gate_resources", [None] * len(gates))
        if not isinstance(measurements, list) or len(measurements) != len(gates):
            raise DriverError("remote resource observations differ from gate selection")
        observations = {
            gate: GateObservation(**measurement)
            for gate, measurement in zip(gates, measurements, strict=True)
            if measurement is not None
        }
        passed = request.get("gate_passes", [None] * len(gates))
        passes = {
            gate: peak
            for gate, peak in zip(gates, passed, strict=True)
            if peak is not None
        }
        recorded = request.get("gate_work", [None] * len(gates))
        if not isinstance(recorded, list) or len(recorded) != len(gates):
            raise DriverError("remote gate work differs from gate selection")
        config = GateConfig.load(repo / "tools/proof_plan.toml")
        refused = _refused_toolchains(output)
        deferred = [
            ordinal
            for ordinal, gate in enumerate(gates)
            if refused.intersection(config.admitted_toolchain_names([gate]))
        ]
        result["deferred"] = deferred
        result["refused_toolchains"] = refused_reasons(output)
        admitted = tuple(
            ordinal for ordinal in range(len(gates)) if ordinal not in deferred
        )
        runnable = [gates[ordinal] for ordinal in admitted]
        env = dict(os.environ)
        bind_repo_src_pythonpath(repo, env)
        env["PYTHONPATH"] = os.pathsep.join(
            (str(repo), env["PYTHONPATH"], str(output.parent))
        )
        prepared = config.prepare(
            runnable,
            baseline=env,
            prepare_python=lambda baseline, needed: drv.prepare_gate_environment(
                repo, baseline, requires_python=needed
            ),
        )
        if prepared.deferred:
            raise DriverError(
                "remote host cannot admit all selected gates: "
                + "; ".join(item.diagnostic() for item in prepared.deferred)
            )
        outputs = config.cargo_outputs(prepared.environments, runnable)
        capacity = admit_selected_output_capacity(
            outputs, prepared.environments, reservation=reservation
        )
        for environment in prepared.environments.values():
            RunContext(repo).materialize_environment(
                environment.environment, protected_python_root=environment.python_root
            )
        purpose = FarmPurpose(request["purpose"])
        # A hand rerun of a record (no arrival) belongs to no try.
        place = (
            QueuePlace(trunk_loop.arrival_ns(record), ends_at)
            if purpose.work_class is HostWorkClass.TRY_RUN and "arrived_at" in record
            else None
        )
        result["toolchains"] = prepared.fingerprints
        output.mkdir(parents=True, exist_ok=True)
        with (output / "gate-events.jsonl").open("x", encoding="utf-8") as events:
            runtime = drv._gate_runtime(
                git,
                request["commit"],
                repo=repo,
                policy=(repo / "tools/proof_plan.toml").read_text(encoding="utf-8"),
                config=config,
                environments=prepared.environments,
                cargo_outputs=outputs,
                capacity_requirements=capacity,
                progress=drv._IntegrationProgress(
                    source_commit=request["commit"],
                    gate_total=len(gates),
                    stream=events,
                ),
                toolchains=prepared.fingerprints,
                mode=landing_mode(purpose),
                # A post-submit corpus took 9499.8 s. Its service's
                # deadline bounds the whole job, including each command.
                gate_timeout=(
                    trunk_loop.ORPHANED_RUN_AGE.total_seconds()
                    if purpose is FarmPurpose.POSTSUBMIT
                    else FAST_LANDING_BUDGET.seconds
                    if request["keep_going"]
                    else None
                ),
            )
            # Farm exec accepts arbitrary commands, including scripts outside the
            # checked tree (HF-1123). Only the consumer gate's declared importer
            # selection can share cached passes with the landing executor.
            if purpose in (FarmPurpose.EXEC, FarmPurpose.MEASUREMENT) and any(
                not gate.pytest and gate.command != backend_prebuild_command()
                for gate in gates
            ):
                runtime = replace(runtime, result_cache=None)
            runtime = replace(
                runtime,
                receipt_path=output / "proof.json",
                output_dir=output,
                base_controller=_replay_controller(record),
                report_phase=ignore_phase
                if slot_fd is None
                else PhaseRecord(output.parent / PHASE_RECORD).report,
                pytest_timing_dir=staged_pytest_timing_directory(output, env),
                observations=observations,
                passes=passes,
                work={
                    gate: seconds
                    for gate, seconds in zip(gates, recorded, strict=True)
                    if seconds is not None
                },
                recover_farm_capacity=recover_farm_capacity
                if slot_fd is not None
                else None,
                # A standalone exec may already have committed effects. Only
                # its caller can decide whether to repeat the command.
                retry_failures=purpose
                not in (FarmPurpose.EXEC, FarmPurpose.MEASUREMENT)
                and not (
                    request["keep_going"]
                    and purpose in (FarmPurpose.LANDING, FarmPurpose.PRECHECK)
                ),
                integration=purpose.integration,
                work_class=purpose.work_class,
                batch_cpus=purpose.batch_cpus(record.get("batch_cpus")),
                place=place,
                worker_cgroup=WorkerCgroup.current()
                if trunk_loop.record_enforcement(record) is MemoryEnforcement.CGROUP
                else None,
            )
            if run_ends_at is not None:
                # The try's clock is on the controller. It does not count this
                # run's waits, so this copy of its run bound does not either.
                clock = TryRunClock(
                    "farm run",
                    max(0.0, run_ends_at - time.monotonic()),
                    wait_seconds=math.inf,
                )
                arm = clock.arm("farm run")
                arm.report(TryPhase.ADMITTED)
                publish_phase = runtime.report_phase

                def report_phase(phase: TryPhase, holder: str) -> None:
                    arm.report(phase, holder)
                    publish_phase(phase, holder)

                runtime = replace(
                    runtime, report_phase=report_phase, try_run_left=clock.run_left
                )
            if place is not None:
                runtime = replace(
                    runtime,
                    cancelled=place.expired,
                    cancel_reason=CancelReason.PLACE_BOUND,
                )
            reused = _landing_passes(record, runnable, config=config, runtime=runtime)
            if reused:
                result["reused"] = [i for i, gate in enumerate(gates) if gate in reused]
            remaining = [i for i in admitted if gates[i] not in reused]
            status = TerminalStatus.SUCCESS
            if remaining:
                try:
                    with place or contextlib.nullcontext():
                        run_selected_gates(
                            [gates[i] for i in remaining],
                            runtime,
                            seconds,
                            keep_going=request["keep_going"],
                            ordinals=tuple(i + 1 for i in remaining),
                        )
                except GatesNotRun as exc:
                    status, result["error"] = TerminalStatus.UNPROVEN, str(exc)
        if len(runtime.passed) + len(runtime.not_run) != len(remaining):
            raise DriverError("remote executor omitted selected gates")
        drv._assert_integration_source(git, request["commit"])
        unfit = {item.gate for item in runtime.not_run}
        result.update(
            status=status,
            source_tree_state=SourceTreeState.CLEAN,
            passed=[
                ordinal
                for ordinal, gate in enumerate(gates)
                if ordinal not in deferred and gate not in unfit
            ],
        )
    except CandidateFailure as exc:
        result.update(
            status=TerminalStatus.FAILURE,
            source_tree_state=SourceTreeState.CLEAN,
            error=str(exc),
            failed=exc.shown,
            passed=[
                ordinal
                for ordinal, gate in enumerate(gates)
                if gate in reused or (runtime is not None and gate in runtime.passed)
            ],
        )
    except GateHandoverFailed as exc:
        # An infrastructure stop. The gates that finished keep their results.
        result.update(
            error=str(exc),
            failed=exc.failed.shown if exc.failed else (),
            passed=[
                ordinal
                for ordinal, gate in enumerate(gates)
                if gate in reused or gate in exc.passed
            ],
        )
    except Exception as exc:
        result["error"] = trunk_loop.failure_text(exc)
        # BaseException and unresolved owned children must never publish completion.
        if getattr(exc, "owned_process", None) is not None:
            raise
    if runtime is not None and runtime.not_run:
        result["not_run"] = [
            {
                "gate": gates.index(item.gate),
                "floor_bytes": item.floor_bytes,
                "class_bytes": item.class_bytes,
                "stopped_bytes": item.stopped_bytes,
            }
            for item in runtime.not_run
        ]
    trunk_loop.write_json(output / "receipt.json", result)
    return 0 if result["status"] is TerminalStatus.SUCCESS else 1


def exec_remote(argv: Sequence[str]) -> int:
    """Run one command at the checkout's HEAD on a farm host; report its logs.

    A lane offloads a heavy sweep (a differential family, a crate test cell)
    from a saturated development host: the command runs through the same
    staged-source landing executor a remote landing uses, so the farm runs
    the selected commit. Moving the caller's checkout cannot invalidate the
    staged worker's receipt. Nothing is published.
    """
    from tools import trunk_loop

    parser = argparse.ArgumentParser(
        prog="trunk_landing.py exec",
        description="run one command at the checkout's HEAD on a farm host",
    )
    parser.add_argument("--repo", type=Path, default=Path.cwd())
    parser.add_argument(
        "--measurement",
        action="store_true",
        help="queue a measurement after worker proofs",
    )
    parser.add_argument(
        "--toolchain",
        action="append",
        default=[],
        help="a toolchain the command needs (python, uv, cargo, rustc, node, ...)",
    )
    from tools.proof_plan import CargoTargetAccess

    parser.add_argument(
        "--cargo-target-access",
        choices=[value.value for value in CargoTargetAccess],
        help="the command's declared target effect, including none for a toolchain probe",
    )
    trunk_loop.add_cost_argument(parser)
    parser.add_argument("command", nargs=argparse.REMAINDER)
    args = parser.parse_args(argv)
    command = args.command[1:] if args.command[:1] == ["--"] else args.command
    if not command:
        parser.error("give the command after --")
    repo = args.repo.resolve()
    purpose = FarmPurpose.MEASUREMENT if args.measurement else FarmPurpose.EXEC
    if farm_platform(repo, purpose) is None:
        parser.error("no eligible farm inventory on this controller")
    commit = trunk_loop.checked(["git", "-C", str(repo), "rev-parse", "HEAD^{commit}"])
    from tools.proof_command_argv import pytest_arguments

    try:
        # The executor classifies every gate this way; refuse here, not remotely.
        pytest = pytest_arguments(command, root=repo) is not None
        access = CargoTargetAccess.resolve(args.toolchain, args.cargo_target_access)
    except ValueError as exc:
        parser.error(
            f"{exc}; spell the command as the plan's gates are (`python ...` with "
            "--toolchain python), not through a uv launcher"
        )
    gate = SelectedGate(
        tuple(command), tuple(args.toolchain), pytest=pytest, cargo_target_access=access
    )
    config = GateConfig.load(repo / "tools/proof_plan.toml")
    try:
        run = run_remote(
            repo,
            commit,
            [gate],
            config=config,
            purpose=purpose,
            expected_seconds=args.expected_seconds,
        )
        seconds, logs = run.seconds, run.logs
        if run.deferred:
            print(
                f"farm: {run.logs.parent.parent.name} deferred this command: it refused a toolchain "
                f"in its closure ({', '.join(sorted(gate.toolchains))}); see {logs}",
                file=sys.stderr,
            )
            return 1
    except CandidateFailure as exc:
        print(f"farm: command failed at {commit}: {exc}", file=sys.stderr)
        return 1
    print(
        f"farm: command passed on {run.logs.parent.parent.name} at {commit} in "
        f"{seconds[0][0]:.1f} s; logs: {logs}"
    )
    return 0


def main() -> int:
    if sys.argv[1:2] == ["exec"]:
        return exec_remote(sys.argv[2:])
    if sys.argv[1:2] == ["reclaim"]:
        parser = argparse.ArgumentParser(
            prog="trunk_landing.py reclaim",
            description="Run only the farm collector under a worker slot, even below the build floor.",
        )
        parser.add_argument("--repo", type=Path, default=Path.cwd())
        args = parser.parse_args(sys.argv[2:])
        repo = args.repo.resolve()
        if farm_platform(repo, FarmPurpose.EXEC) is None:
            parser.error("no eligible farm inventory on this controller")
        from molt.disk_capacity import reclaim_target_bytes

        failures = []
        for host in _pinned_hosts(_inventory_path(repo)):
            # Reclaim is maintenance of every farm host, whatever work
            # its inventory row admits.
            if not host.gate_purposes:
                continue
            try:
                state = farm_state(host)
                target = reclaim_target_bytes({})
                if state.protects_postsubmit():
                    print(f"{host.name}: postsubmit active or holder unknown")
                elif state.free_bytes < target:
                    reclaim_remote(
                        repo,
                        host.name,
                        reason=f"{state.free_bytes} free bytes below {target}",
                    )
                else:
                    print(f"{host.name}: {state.free_bytes} free bytes meet {target}")
            except (
                OSError,
                RuntimeError,
                ValueError,
                subprocess.SubprocessError,
            ) as exc:
                failures.append(f"{host.name}: {exc}")
        if failures:
            parser.error(", ".join(failures))
        return 0
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--record", type=Path, required=True)
    from molt.disk_capacity import BatchReservation

    parser.add_argument("--reserved-bytes", type=int)
    parser.add_argument("--slot-fd", type=int)
    # The worker's `time.monotonic` value at which the try's bound ends.
    parser.add_argument("--ends-at", type=float)
    # The same for the try's run bound, if its gates never wait.
    parser.add_argument("--run-ends-at", type=float)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    return execute(
        json.loads(args.record.read_text(encoding="utf-8")),
        args.output,
        slot_fd=args.slot_fd,
        reservation=BatchReservation(args.reserved_bytes)
        if args.reserved_bytes is not None
        else None,
        ends_at=args.ends_at,
        run_ends_at=args.run_ends_at,
    )


if __name__ == "__main__":
    raise SystemExit(main())

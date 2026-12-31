"""Repair a lane and check its static gates before queue admission.

Explicit handoff and fast landing also run the selected try gates. Their
budget begins after repair and static checks. The queue executes the merged
selection in the batch, without a speculative try run on the lane.
"""

from __future__ import annotations

from typing import TYPE_CHECKING

import json
import secrets
import time
from collections.abc import Callable, Sequence
from dataclasses import dataclass, field, replace
from enum import StrEnum
from concurrent.futures import ThreadPoolExecutor, as_completed
from threading import Event
from pathlib import Path
from types import ModuleType

from tools.driver_errors import CandidateFailure, DriverError, GateFailure
from tools.git_identity import merge_base
from tools.molt_dev_common import _ok, _say, _step, _warn
from tools import molt_dev_policy
from tools.molt_dev_policy import (
    GATES_CONFIG_NAME,
    Deferred,
    GateConfig,
    PrecheckBudget,
    PreparedGates,
    SelectedGate,
    select_landing_gates,
)
from tools.molt_dev_gates import (
    CancelReason,
    GateCancellation,
    GateVerdict,
    GateRuntime,
    admit_selected_output_capacity,
    concurrent_gate_limit,
    display,
    gate_time_summary,
    run_selected_gates,
)
from tools.molt_dev_try_run import TryArm, TryPhase, TryRunClock

REPAIR_SUBJECT = "Apply the landing repairs the read-only gates ask for"


if TYPE_CHECKING:
    from tools.trunk_landing import RemoteRun
    from tools import molt_dev


def _driver() -> ModuleType:
    """The canonical driver; imported late because it imports the queue."""
    from tools import molt_dev

    return molt_dev


def repair_steps(config: GateConfig, *, base: str) -> list[SelectedGate]:
    """The plan's repair commands, bound to ``base``, with their toolchains."""
    from tools.proof_plan import bind_local_gate_command

    try:
        return [
            SelectedGate(
                bind_local_gate_command(command, upstream_commit=base),
                config.prerequisites[f"local.repair.{index}"].toolchains,
            )
            for index, command in enumerate(config.repair)
        ]
    except (KeyError, ValueError) as exc:
        raise CandidateFailure(f"invalid repair declaration: {exc}") from exc


def run_repairs(repo: Path, config: GateConfig, *, base: str, session_id: str) -> None:
    """Run the plan's repairs in ``repo`` in order, admitted as gates are.

    Repairs rewrite the checkout, so they never defer: a missing toolchain
    stops here with the gate's own diagnostic.
    """
    drv = _driver()
    steps = repair_steps(config, base=base)
    prepared = config.prepare(
        steps,
        baseline=drv.gate_environment(repo, session_id=session_id),
        prepare_python=lambda environment, needed: drv.prepare_gate_environment(
            repo, environment, requires_python=needed
        ),
    )
    if prepared.deferred:
        raise DriverError(
            "repair cannot defer; "
            + "; ".join(item.diagnostic() for item in prepared.deferred)
        )
    for step in steps:
        if drv.run_gate(step.command, repo, prepared.environments[step.toolchains]):
            raise CandidateFailure(
                f"repair failed: {display(step.command)}; the checkout keeps "
                "what earlier steps changed: commit or discard it, then land again"
            )


class RepairRefusal(DriverError):
    """``land`` refused to commit a repair; nothing was committed or queued."""


class EnrolledLaneRefusal(RepairRefusal):
    """A pending landing request pins this branch; a repair would move it."""

    def __init__(self, request_id: str, head: str) -> None:
        super().__init__(
            f"landing request {request_id} pins this checkout at {head}; a repair "
            "commit would move an enrolled branch: wait for its result or withdraw it"
        )
        self.request_id = request_id


class RepairScopeRefusal(RepairRefusal):
    """The checkout changed paths no declared repair may write."""

    def __init__(self, paths: tuple[str, ...]) -> None:
        super().__init__(
            "the checkout changed paths outside the lane's diff since its merge "
            "base (another writer); nothing was committed:\n"
            + "\n".join(f"      {path}" for path in paths)
        )
        self.paths = paths


def _repair_scope(git, head: str, base: str) -> frozenset[str]:
    """Paths a repair may write: the lane's own diff."""
    lane = git._run(["diff", "--name-only", "-z", "--no-renames", base, head]).stdout
    return frozenset(path for path in lane.split("\0") if path)


def _pending_request(git, repo: Path):
    """The pending landing request that pins this checkout, if any."""
    from tools.molt_dev_queue import pending, queue_paths

    branch = git.symbolic_head()
    for request in pending(queue_paths(repo)):
        if (branch is not None and request.branch == branch) or Path(
            request.worktree
        ).resolve() == repo.resolve():
            return request
    return None


def _changed_paths(git) -> list[str]:
    """Tracked edits, deletions and new files in the checkout, sorted."""
    paths = {
        path
        for arguments in (
            ["ls-files", "-z", "--modified", "--deleted"],
            ["ls-files", "-z", "--others", "--exclude-standard"],
        )
        for path in git._run(arguments).stdout.split("\0")
        if path
    }
    return sorted(paths)


def merge_main(git: molt_dev.Git, repo: Path, base: str) -> str:
    """Merge ``base`` into the lane unless it is already an ancestor; a
    conflict that only generated outputs own is regenerated, any other aborts."""
    drv = _driver()
    head = drv.require_git_object_id(git.head_sha(), label="lane head")
    if git.is_ancestor(base, head):
        _ok(f"lane already contains {git.short(base)}; no merge")
        return head
    if (request := _pending_request(git, repo)) is not None:
        raise EnrolledLaneRefusal(request.id, request.head)
    _step(f"merge {git.short(base)} into the lane")
    merged = git._run(["merge", "--no-ff", "--no-edit", base], check=False)
    if merged.returncode != 0:
        from tools.generated_merge import GeneratedMergeError, resolve_generated_merge

        try:
            resolved = resolve_generated_merge(
                lambda arguments: git._run(list(arguments), check=False)
            )
        except (GeneratedMergeError, OSError, ValueError) as exc:
            resolved = False
            _warn(f"generated-merge resolution failed: {exc}")
        if not resolved:
            if (
                git._run(
                    ["rev-parse", "-q", "--verify", "MERGE_HEAD"], check=False
                ).returncode
                == 0
            ):
                git._run(["merge", "--abort"])
            raise DriverError(
                f"merging {git.short(base)} into the lane conflicts outside "
                "generated outputs; the merge was aborted. Resolve it in the lane "
                "(python -B tools/generated_merge.py merge origin/main), then land "
                f"again.\n{merged.stdout.strip()}\n{merged.stderr.strip()}"
            )
    merged_head = drv.require_git_object_id(git.head_sha(), label="merged lane head")
    drv._assert_integration_source(git, merged_head)
    _ok(f"merged: {git.short(head)} -> {git.short(merged_head)}")
    return merged_head


def repair_landing(
    git, repo: Path, *, head: str, upstream: str, session_id: str
) -> str:
    """Apply ``head``'s declared repairs and commit any change; return the tip.

    The checkout is clean before (``_assert_integration_source``), so every
    path the repairs leave changed is theirs; the commit names exactly those
    paths. The installed Git hooks run on it like on any commit; a hook that
    refuses it stops the landing.
    """
    drv = _driver()
    drv._assert_integration_source(git, head)
    policy = git._run(["show", f"{head}:tools/{GATES_CONFIG_NAME}"]).stdout
    try:
        config = GateConfig.parse(
            policy, f"{head}:tools/{GATES_CONFIG_NAME}", root=repo
        )
    except DriverError as exc:
        raise CandidateFailure(str(exc), code=exc.code) from exc
    if not config.repair:
        return head
    if (request := _pending_request(git, repo)) is not None:
        raise EnrolledLaneRefusal(request.id, request.head)
    base = merge_base(head, upstream, run_git=lambda args: git._run(args).stdout)
    _step(f"repair in the lane ({len(config.repair)} declared step(s))")
    started = time.monotonic()
    run_repairs(repo, config, base=base, session_id=session_id)
    paths = _changed_paths(git)
    if not paths:
        _ok(f"repairs changed nothing ({time.monotonic() - started:.1f} s)")
        drv._assert_integration_source(git, head)
        return head
    if git.head_sha() != head:
        raise DriverError("landing source HEAD moved during its repairs")
    scope = _repair_scope(git, head, base)
    if outside := tuple(path for path in paths if path not in scope):
        raise RepairScopeRefusal(outside)
    # Literal, NUL-framed pathspecs keep unusual names exact and a large
    # generated family below Windows' command-line limit.
    framed = "".join(f"{path}\0" for path in paths)
    spec = ["--pathspec-from-file=-", "--pathspec-file-nul"]
    git._run(["--literal-pathspecs", "add", "--all", *spec], input_text=framed)
    committed = git._run(
        ["--literal-pathspecs", "commit", "-q", "-m", REPAIR_SUBJECT, *spec],
        check=False,
        input_text=framed,
    )
    if committed.returncode != 0:
        raise CandidateFailure(
            f"the repair commit failed (exit {committed.returncode}); a Git hook "
            "or Git refused it, and the checkout keeps the staged repairs:\n"
            + "\n".join(
                stream.strip()
                for stream in (committed.stdout, committed.stderr)
                if stream.strip()
            )
        )
    repaired = drv.require_git_object_id(git.head_sha(), label="repaired landing")
    drv._assert_integration_source(git, repaired)
    _ok(
        f"committed {len(paths)} repaired path(s) as {git.short(repaired)} "
        f"({time.monotonic() - started:.1f} s): "
        + ", ".join(paths[:8])
        + (" ..." if len(paths) > 8 else "")
    )
    return repaired


@dataclass(frozen=True)
class TryRunRefusal:
    """The try-run gates the precheck did not finish, and why."""

    verdict: GateVerdict
    gates: tuple[SelectedGate, ...]
    detail: str
    # The refused gates as a landing executor record (tools/trunk_landing.py
    # --record): a rerun prepares each gate's interpreter and toolchains
    # exactly as the landing does, so no caller names an interpreter.
    record: Path | None = None
    # The phase whose bound stopped the try; None when no bound did.
    ended: TryPhase | None = None
    # The farm comparison spent its whole run budget. A wait never does.
    exhausted_budget: bool = False


@dataclass(frozen=True)
class GateRun:
    """One executed phase with the passing attempts' stdout locations."""

    phase: str  # "static" or "try-run"
    output_dir: Path
    gates: tuple[SelectedGate, ...]
    passed_logs: dict[str, Path] = field(default_factory=dict)
    exit_codes: dict[str, int | None] = field(default_factory=dict)
    failure: str | None = None
    farm_host: str | None = None

    def log(self, gate: SelectedGate) -> Path:
        if path := self.passed_logs.get(display(gate.command)):
            return path
        return self.output_dir / f"gate-{self.gates.index(gate) + 1:03d}.stdout.log"


@dataclass(frozen=True)
class PrecheckResult:
    """What one lane precheck ran; ``refusal`` names what it left undone."""

    passed: tuple[SelectedGate, ...]
    refusal: TryRunRefusal | None
    budget: PrecheckBudget
    toolchain_root: Path = field(kw_only=True)
    # The try's phases, waits and bounds, which the red comparison continues.
    clock: TryRunClock = field(kw_only=True)
    # The executed blocks, for a landing receipt's per-gate logs and counts.
    runs: tuple[GateRun, ...] = ()
    # Seconds per gate, keyed by its displayed command.
    seconds: tuple[tuple[str, float], ...] = ()
    # Selected gates the precheck does not run: the queue batch's.
    outside_precheck: tuple[SelectedGate, ...] = ()
    # Earlier passing records retained by the same admission used by queue replay.
    carried: tuple[dict, ...] = ()
    # Data readers of the change that presubmit leaves to postsubmit.
    postsubmit_only: tuple[str, ...] = ()
    # Selected gates this host cannot prove, each with the cell that owns it.
    deferred: tuple[Deferred, ...] = ()
    parallel_base: tuple[PrecheckResult, ...] = ()

    @property
    def verdict(self) -> GateVerdict:
        if self.refusal is not None:
            return self.refusal.verdict
        if not all(item.unanswered for item in self.deferred):
            return GateVerdict.REFUSED
        passed = set(self.passed)
        if any(gate not in passed for run in self.runs for gate in run.gates):
            return GateVerdict.FAILED
        return GateVerdict.PASSED

    def report(self) -> str:
        assert self.refusal is not None
        return (
            f"precheck try run {self.refusal.verdict.value}: "
            f"{self.refusal.detail}; {len(self.passed)} gate(s) passed; it refused "
            f"{len(self.refusal.gates)} gate(s) that were still running or not yet "
            "started, and the queue's batch runs them:\n"
            + "\n".join(f"      {display(gate.command)}" for gate in self.refusal.gates)
            + (
                ""
                if self.refusal.record is None
                else "\n    rerun them on this commit with the landing executor:\n"
                f"      uv run python tools/trunk_landing.py --record "
                f"{self.refusal.record} --output {self.refusal.record.parent / 'rerun'}"
            )
        )


def keep_going_report(result: PrecheckResult) -> tuple[str, bool]:
    """One row per gate run: exit code, failed tests, and the failed node ids
    grouped by the first line of their error, each class once with its count;
    and whether any gate did not pass."""
    from molt.pytest_junit import PytestOutcome, junit_results
    from tools.molt_dev_gates import gate_evidence_directories

    lines = ["gate | exit | failed tests | command"]
    failed = False
    for run in result.runs:
        directories = gate_evidence_directories(run.output_dir)
        for ordinal, gate in enumerate(run.gates, start=1):
            shown = display(gate.command)
            errors: dict[str, dict[str, int]] = {}
            nodes = {
                node: test.failure
                for directory in directories
                if (report := directory / f"gate-{ordinal:03d}.junit.xml").is_file()
                for node, test in junit_results(report, allow_uncollected=True).items()
                if test.outcome in (PytestOutcome.FAILED, PytestOutcome.UNCOLLECTED)
            }
            for node, failure in sorted(nodes.items()):
                first = (failure.message if failure else "").strip().splitlines()
                owner = node.rpartition("::")[0] or node
                group = errors.setdefault(first[0] if first else "(no message)", {})
                group[owner] = group.get(owner, 0) + 1
            failed = failed or gate not in result.passed
            code = run.exit_codes.get(shown)
            lines.append(
                f"{run.phase} {ordinal} | {'-' if code is None else code} | "
                f"{len(nodes)} | {shown[:120]}"
            )
            lines += [
                f"    {count} x {owner}: {error[:160]}"
                for error, owners in errors.items()
                for owner, count in owners.items()
            ]
        if run.failure is not None:
            lines.append(run.failure)
    # A deferral is not a failure: it names the cell that proves the gate.
    lines += [
        f"deferred | - | - | {item.owner or 'no proof cell'}: "
        f"{display(item.command.command)[:120]}"
        for item in result.deferred
    ]
    return "\n".join(lines), failed


def _write_refused_record(
    git: molt_dev.Git,
    repo: Path,
    head: str,
    refused: tuple[SelectedGate, ...],
    output: Path,
    *,
    config: GateConfig,
) -> Path:
    """Write ``refused`` as a landing executor record beside the try run's logs."""
    from tools.cross_run import FarmPurpose
    from tools.trunk_landing import landing_request

    record = output / "refused-gates.json"
    request = landing_request(
        head,
        git.rev_parse(f"{head}^{{tree}}"),
        refused,
        config=config,
        keep_going=False,
        purpose=FarmPurpose.PRECHECK,
    )
    payload = {"landing": request, "checkout": str(repo)}
    record.parent.mkdir(parents=True, exist_ok=True)
    record.write_text(json.dumps(payload, indent=2) + "\n", encoding="utf-8")
    return record


class FarmQueued(StrEnum):
    """What a precheck does when the farm would queue its gates. These are
    the only outcomes; the precheck prints the one it took, once."""

    # Every queued gate runs on this host.
    RUN_HERE = "run here"
    # Gates this host can run run here; gates bound to the farm's OS wait.
    SPLIT = "run here, farm-only gates wait"


def _farm_wait(
    repo: Path, gates: Sequence[SelectedGate], config: GateConfig
) -> str | None:
    """Why the farm's best host would queue ``gates`` (no slot, or no room
    beyond the busy slots' declared growth), or None if it admits them now."""
    from tools.cross_run import FarmPurpose
    from tools.trunk_landing import place_run

    selected, placement = place_run(repo, FarmPurpose.PRECHECK, gates, config=config)
    facts = placement["candidates"][selected]
    if facts.get("wait_target"):
        return f"{selected}: no free slot or room beyond the busy slots"
    if facts.get("wait_resources"):
        return f"{selected}: memory is committed to other work"
    return None


class PrecheckMode(StrEnum):
    """The caller's one admission decision for this attempt."""

    ENROLL = "enroll"
    CHECK = "check"
    DIAGNOSE = "diagnose"
    LAND = "land"
    REPAIR = "repair"

    @property
    def collect_all(self) -> bool:
        return self in (PrecheckMode.DIAGNOSE, PrecheckMode.REPAIR)

    def selects(self, gate: SelectedGate) -> bool:
        return gate.static if self is PrecheckMode.ENROLL else gate.precheck


@dataclass(frozen=True, slots=True)
class Replay:
    """Run the candidate selection on its exact parent with the same profiles."""

    gates: tuple[SelectedGate, ...]
    toolchain_root: Path
    farm_host: str | None
    local_gates: frozenset[SelectedGate]

    def __post_init__(self) -> None:
        if not self.gates:
            raise ValueError("a replay needs an uncovered obligation")


def precheck_landing(
    git,
    repo: Path,
    *,
    head: str,
    upstream: str,
    session_id: str,
    budget: PrecheckBudget | None = None,
    clock: TryRunClock | None = None,
    request: PrecheckMode | Replay,
    approved_tests: tuple[str, ...] = (),
    controller_repo: Path | None = None,
    carry_prior: (
        Callable[[list[SelectedGate]], tuple[list[SelectedGate], list[dict]]] | None
    ) = None,
    proven: Callable[[SelectedGate], bool] | None = None,
    upstream_advanced: Callable[[], bool] = lambda: False,
) -> PrecheckResult:
    """Run ``head``'s static gates, then its try run within ``budget``.

    A base replay continues its candidate's ``clock``.

    When ``upstream_advanced`` turns true, the running gates stop and
    ``GateCancellation(UPSTREAM_ADVANCED)`` propagates (``land --fast``).

    Enrollment checks statics. Repair collects all affected results for
    comparison against the exact base. Replay uses those commands with
    the same profiles. Deferred gates remain with postsubmit.
    """
    if isinstance(request, Replay):
        if controller_repo is None:
            raise ValueError("base replay requires the candidate repository")
        mode = PrecheckMode.REPAIR
    else:
        controller_repo = repo
        mode = request
    drv = _driver()
    from tools.molt_dev_queue import queue_paths, recent_postsubmit_failures
    from tools.cross_run import FarmPurpose
    from tools.trunk_landing import farm_platform

    farm_host = (
        None
        if mode in (PrecheckMode.ENROLL, PrecheckMode.DIAGNOSE)
        or (isinstance(request, Replay) and request.farm_host is None)
        else farm_platform(repo, FarmPurpose.PRECHECK)
    )
    if isinstance(request, Replay) and request.farm_host and farm_host is None:
        raise DriverError(f"base replay host {request.farm_host} is unavailable")
    budget = budget or molt_dev_policy.PRECHECK_BUDGET
    clock = clock or TryRunClock(f"landing try run ({git.short(head)})", budget.seconds)
    base = merge_base(head, upstream, run_git=lambda args: git._run(args).stdout)
    recent = recent_postsubmit_failures(queue_paths(repo))
    policy, config, touched, gates, _matched = select_landing_gates(
        git,
        repo,
        head,
        base,
        extra=[],
        recent_failures=recent,
        fail_fast=not mode.collect_all,
        comparison=mode is PrecheckMode.REPAIR,
        execution=farm_host,
    )
    # The same selection object that chose the gates (GateConfig memoizes it).
    postsubmit_only = molt_dev_policy.left_to_postsubmit(
        config.graph_selection(touched, recent_failures=recent), gates
    )
    selected = [gate for gate in gates if mode.selects(gate)]
    if approved_tests:
        if request is not PrecheckMode.REPAIR or farm_host is None:
            raise DriverError("owner-approved comparison requires the farm")
        profile = molt_dev_policy.LandingMode.PRESUBMIT.backend_cargo_profile
        trials = [
            gate.bind_backend_profile(profile)
            for gate in molt_dev_policy.red_test_gates(approved_tests, config)
        ]
        selected = [
            *(gate for gate in gates if gate.static),
            *molt_dev_policy.with_backend_prebuild(
                trials, config=config, profile=profile
            ),
        ]
    outside_precheck = tuple(gate for gate in gates if gate not in selected)
    if isinstance(request, Replay):
        from tools.landing_receipt import LandingBackendCargoProfile

        profile = next(
            (g.backend_profile for g in request.gates if g.backend_profile is not None),
            LandingBackendCargoProfile.RELEASE_FAST,
        )
        selected = molt_dev_policy.with_backend_prebuild(
            request.gates,
            config=config,
            profile=profile,
        )
        outside_precheck = ()
    skipped: tuple[SelectedGate, ...] = ()
    if proven is not None:
        skipped = tuple(gate for gate in selected if proven(gate))
        selected = [gate for gate in selected if gate not in skipped]
        if skipped:
            _step(
                f"the consumer gate's receipt for this tree ran {len(skipped)} "
                "selected gate(s); the precheck does not run them again"
            )
    carried: tuple[dict, ...] = ()
    if carry_prior is not None:
        selected, admitted_records = carry_prior(selected)
        carried = tuple(admitted_records)
    tried = sum(1 for gate in selected if not gate.static)
    _step(
        f"static gates in the lane ({len(selected)} of {len(gates)} selected gate(s); "
        "no try run)"
        if mode is PrecheckMode.ENROLL
        else f"precheck in the lane ({len(selected)} of {len(gates)} selected gate(s), "
        f"{tried} of them the try run within {budget.seconds:.0f} s)"
    )
    expected = request.toolchain_root if isinstance(request, Replay) else None
    baseline = drv.gate_environment(
        repo, session_id=session_id, toolchain_root=expected, create_dirs=bool(selected)
    )
    toolchain_root = Path(baseline["MOLT_TARGET_ROOT"])
    if expected is not None and toolchain_root != expected:
        return PrecheckResult(
            (),
            TryRunRefusal(
                GateVerdict.REFUSED,
                tuple(selected),
                f"toolchain root mismatch: candidate {expected}, base {toolchain_root}",
            ),
            budget,
            toolchain_root=toolchain_root,
            clock=clock,
        )
    if not selected:
        return PrecheckResult(
            (),
            None,
            budget,
            toolchain_root=toolchain_root,
            clock=clock,
            outside_precheck=outside_precheck,
            carried=carried,
            postsubmit_only=postsubmit_only,
        )
    drv._assert_integration_source(git, head)
    from molt.disk_capacity import DiskCapacityError

    from molt.dx import RunContext
    from tools.proof_plan import CellId

    # Split before admission so the controller cannot defer a farm-only gate.
    split = bool(
        farm_host
        and not approved_tests
        and request in (PrecheckMode.LAND, PrecheckMode.REPAIR)
    )
    if split and farm_host:
        remote = tuple(
            g for group in config.farm_groups(farm_host, selected) for g in group
        )
        left_out = ()
    else:
        remote, left_out = (
            config.farm_share(farm_host, selected) if farm_host else ((), ())
        )
    if approved_tests and any(not g.static and g not in remote for g in selected):
        raise DriverError("approved tests require farm execution")
    if isinstance(request, Replay):
        remote = tuple(gate for gate in remote if gate not in request.local_gates)

    def admit(gates: Sequence[SelectedGate]) -> PreparedGates:
        admitted = config.prepare(
            list(gates),
            baseline=baseline,
            prepare_python=lambda environment, needed: drv.prepare_gate_environment(
                repo, environment, requires_python=needed
            ),
        )
        for context in admitted.environments.values():
            RunContext(repo).materialize_environment(
                context.environment, protected_python_root=context.python_root
            )
        return admitted

    prepared = admit(
        [gate for gate in selected if gate not in remote and gate not in left_out]
    )
    runnable = prepared.runnable()
    # Each gate that no executor runs, with what it lacks.
    deferred = [
        *prepared.deferred,
        *(
            molt_dev_policy.Deferred(
                gate,
                tuple(
                    molt_dev_policy.Prerequisite(
                        molt_dev_policy.PrerequisiteKind.EXECUTION_CELL, cell
                    )
                    for cell in gate.cells
                ),
                CellId(gate.cells[0]),
            )
            for gate in left_out
        ),
    ]

    if split and farm_host:
        from tools.trunk_landing import silent_hosts

        # A gate this host can run, or that has no cell, is never left out.
        here = config.foreign_cells()
        bound = [gate for gate in remote if not config.runs_on(gate, here)]
        for group in config.farm_groups(farm_host, bound):
            silent = silent_hosts(
                controller_repo, FarmPurpose.PRECHECK, group, config=config
            )
            if not silent:
                continue
            remote = tuple(gate for gate in remote if gate not in group)
            deferred.extend(
                molt_dev_policy.Deferred(
                    gate,
                    tuple(
                        molt_dev_policy.Prerequisite(
                            molt_dev_policy.PrerequisiteKind.EXECUTION_HOST, name
                        )
                        for name in silent
                    ),
                    CellId(gate.cells[0]),
                )
                for gate in group
            )

    def admit_here(gates: Sequence[SelectedGate]) -> list[SelectedGate]:
        """Admit farm gates that run here after all (a queued farm, or the
        farm's own deferral): this host judges them now."""
        nonlocal prepared
        more = admit(gates)
        prepared = prepared.joined(more)
        deferred.extend(more.deferred)
        return more.runnable()

    static = [gate for gate in runnable if gate.static]
    trial = [gate for gate in runnable if not gate.static]

    def runtime(kind: str, **options):
        drv._assert_integration_source(git, head)
        context = drv._gate_runtime(
            git,
            head,
            repo=repo,
            policy=policy,
            config=config,
            environments=prepared.environments,
            progress=drv._IntegrationProgress(),
            toolchains=prepared.fingerprints,
            # Two landings can replay one base at once, and the executor reads
            # its record back: each run owns its file.
            receipt_kind=f"{kind}-{secrets.token_hex(4)}",
            deferred=tuple(deferred),
            **options,
        )

        if isinstance(request, Replay):
            from tools.controller_source import execution_commit

            return replace(
                context,
                base_controller=execution_commit(
                    controller_repo, type(git)(controller_repo).head_sha()
                ),
            )
        return context

    def run(gates: list[SelectedGate], gate_runtime: GateRuntime) -> None:
        try:
            run_selected_gates(
                gates,
                gate_runtime,
                gate_seconds,
                host_limit=lambda: concurrent_gate_limit(),
                keep_going=mode.collect_all,
            )
        except CandidateFailure as failure:
            if not mode.collect_all or (
                isinstance(failure, GateFailure) and not failure.clean_closure
            ):
                raise

    gate_seconds: list[tuple[float, str]] = []
    checked = replace(
        runtime(
            "precheck",
            cargo_outputs={},
            capacity_requirements={},
            cancelled=upstream_advanced,
            cancel_reason=CancelReason.UPSTREAM_ADVANCED,
            gate_timeout=budget.seconds if mode is PrecheckMode.REPAIR else None,
        ),
        retry_failures=not mode.collect_all,
    )
    if static:
        run(static, checked)
    passed = tuple(checked.passed)
    runs = (
        [GateRun("static", checked.output_dir, tuple(static), {}, checked.exit_codes)]
        if static
        else []
    )

    parallel_base: list[PrecheckResult] = []

    def finish(refusal: TryRunRefusal | None = None) -> PrecheckResult:
        _say(gate_time_summary(gate_seconds))
        result = PrecheckResult(
            passed,
            refusal,
            budget,
            tuple(runs),
            tuple((shown, elapsed) for elapsed, shown in gate_seconds),
            toolchain_root=toolchain_root,
            clock=clock,
            outside_precheck=outside_precheck,
            carried=carried,
            postsubmit_only=postsubmit_only,
            deferred=tuple(deferred),
            parallel_base=tuple(parallel_base),
        )
        if refusal is not None:
            _warn(result.report())
        for item in deferred:
            _warn(item.diagnostic())
        return result

    if not trial and not remote:
        return finish()
    side = "base" if isinstance(request, Replay) else "candidate"
    if farm_host:
        # The farm host runs every try-run gate its OS can admit on the exact
        # commit and returns its gate logs in the same layout. A gate bound only
        # to this host's portability cells (a Mac cell) runs here after it, as
        # an execution platform routes each action (Bazel). Merge, receipt and
        # push stay here (docs/design/trunk_loop.md, "Opt-in remote landing
        # gates").
        from tools.trunk_landing import (
            RemoteGateSuperseded,
            RunLimit,
            run_remote,
            run_remote_keep_going,
        )

        remote = list(remote)
        if (
            mode is not PrecheckMode.REPAIR
            and remote
            and (not split or len(config.farm_groups(farm_host, remote)) == 1)
            and (wait := _farm_wait(repo, remote, config)) is not None
        ):
            # 2026-12-13: a precheck waited 39.5 minutes for room a 2.5-hour
            # postsubmit held, then failed a 7.4 s test. What this host can
            # run runs here; only gates bound to the farm's OS wait for it.
            here = config.foreign_cells()
            moved = [gate for gate in remote if config.runs_on(gate, here)]
            remote = [gate for gate in remote if gate not in moved]
            choice = FarmQueued.SPLIT if remote else FarmQueued.RUN_HERE
            _warn(f"farm queued ({wait}): {choice.value}, {len(remote)} gate(s) wait")
            trial = [*trial, *admit_here(moved)]
        if remote:
            drv._assert_integration_source(git, head)
            from tools.landing_verdicts import (
                independent_replay,
                parent_checkout,
                run_parent,
            )
            from tools.trunk_landing import place_when_free
            from tools.trunk_loop import interrupt_on_termination

            groups = (
                config.farm_groups(farm_host, remote) if split else (tuple(remote),)
            )
            cancel = Event()

            def stopped() -> bool:
                return cancel.is_set() or upstream_advanced()

            def candidate(
                group: tuple[SelectedGate, ...], host: str | None, arm: TryArm
            ) -> RemoteRun:
                limit = RunLimit(stopped, arm)
                with arm:
                    if mode.collect_all:
                        return run_remote_keep_going(
                            controller_repo,
                            head,
                            group,
                            config=config,
                            purpose=FarmPurpose.PRECHECK,
                            limit=limit,
                            base_replay=isinstance(request, Replay),
                            replay_host=host,
                        )
                    return run_remote(
                        controller_repo,
                        head,
                        group,
                        config=config,
                        purpose=FarmPurpose.PRECHECK,
                        limit=limit,
                    )

            def parent(parts: tuple[SelectedGate, ...], host: str) -> PrecheckResult:
                with parent_checkout(git, base) as root:
                    return run_parent(
                        git,
                        root,
                        base,
                        Replay(parts, toolchain_root, host, frozenset()),
                        session_id,
                        clock,
                        stopped,
                    )

            # Place each candidate group before binding its parent's exact
            # host. Both arms still acquire ordinary farm grants. No grant
            # promises room for its sibling.
            try:
                with (
                    interrupt_on_termination(),
                    ThreadPoolExecutor(max_workers=2 * len(groups)) as pool,
                ):
                    try:
                        jobs = {}
                        parents = []
                        for number, group in enumerate(groups, 1):
                            arm = clock.arm(f"{side} farm run {number}")
                            host = (
                                request.farm_host
                                if isinstance(request, Replay)
                                else None
                            )
                            if request is PrecheckMode.REPAIR and not approved_tests:
                                parts = independent_replay(git, base, head, group)
                                host, placement = place_when_free(
                                    controller_repo,
                                    FarmPurpose.PRECHECK,
                                    group,
                                    config=config,
                                    limit=RunLimit(stopped, arm),
                                    comparison=bool(parts),
                                )
                                if parts:
                                    if placement["candidates"][host][
                                        "parallel_comparison"
                                    ]:
                                        parents.append(pool.submit(parent, parts, host))
                                    else:
                                        # The verdict owner replays uncovered parts in
                                        # the original cell after the candidate closes.
                                        _say(
                                            f"    {host}: serial comparison, two peak phases do not fit concurrently"
                                        )
                            jobs[pool.submit(candidate, group, host, arm)] = group
                        for job in as_completed([*jobs, *parents]):
                            job.result()
                        parallel_base.extend(job.result() for job in parents)
                    except BaseException:
                        cancel.set()
                        raise
            except RemoteGateSuperseded as exc:
                # The collector has proved service closure. An incomplete
                # remote block confers no passes on the landing.
                if upstream_advanced():
                    raise GateCancellation(CancelReason.UPSTREAM_ADVANCED) from exc
                if (ended := clock.ended()) is None:
                    raise
                refusal = TryRunRefusal(
                    GateVerdict.CANCELLED,
                    tuple((*remote, *trial)),
                    f"farm try run: {clock.limit_text()}: {exc}",
                    ended=ended,
                    exhausted_budget=ended is not TryPhase.WAITING,
                )
                return finish(refusal)
            for job, group in jobs.items():
                farm = job.result()
                if approved_tests and farm.deferred:
                    raise DriverError("farm deferred approved comparison")
                if isinstance(request, Replay) and farm.deferred:
                    raise DriverError(
                        f"base replay host {request.farm_host} refused a required toolchain"
                    )
                gate_seconds.extend(farm.seconds)
                ran = tuple(
                    group[index]
                    for index in farm.order or range(len(group))
                    if index not in farm.deferred
                )
                remote_passed = (
                    tuple(group[o] for o in farm.passed)
                    if farm.failure is not None
                    else ran
                )
                logs = {
                    display(gate.command): farm.log(index)
                    for index, gate in enumerate(group)
                    if gate.changed_differential and gate in remote_passed
                }
                runs.append(
                    GateRun(
                        "try-run",
                        farm.logs,
                        ran,
                        logs,
                        failure=farm.failure,
                        farm_host=farm.host,
                    )
                )
                passed = (*passed, *remote_passed)
                # Gates whose toolchains the farm could not admit run here if this
                # host admits them.
                trial = [*trial, *admit_here([group[o] for o in farm.deferred])]
        if trial:
            import sys

            from tools.molt_dev_land_fast import (
                host_first_launch_check,
                refuse_first_launch_stall,
            )

            refuse_first_launch_stall(
                host_first_launch_check(), Path(sys.executable).resolve()
            )
            _say(
                f"    {len(trial)} gate(s) bound to this host's cells run here: "
                + ", ".join(display(gate.command) for gate in trial)
            )
        else:
            return finish()
    # Only the capacity verdict is a refusal; any other fault stays a fault.
    cargo_outputs = config.cargo_outputs(prepared.environments, trial)
    try:
        capacity = admit_selected_output_capacity(cargo_outputs, prepared.environments)
    except DiskCapacityError as exc:
        return finish(TryRunRefusal(GateVerdict.REFUSED, tuple(trial), str(exc)))
    tried_runtime = replace(
        runtime(
            "try-run",
            cargo_outputs=cargo_outputs,
            capacity_requirements=capacity,
            cancelled=lambda: clock.expired() or upstream_advanced(),
            cancel_reason=CancelReason.PRECHECK_BUDGET,
        ),
        try_run=clock,
        place=clock.place.local() if clock.place is not None else None,
        arm_follows=mode.collect_all and not isinstance(request, Replay),
        retry_failures=not mode.collect_all,
    )
    refusal = None
    try:
        with clock.arm(f"{side} gates on this host") as arm:
            run(trial, replace(tried_runtime, report_phase=arm.report))
    except DiskCapacityError as exc:
        refused = tuple(gate for gate in trial if gate not in tried_runtime.passed)
        refusal = TryRunRefusal(
            GateVerdict.REFUSED,
            refused,
            str(exc),
            record=_write_refused_record(
                git, repo, head, refused, tried_runtime.output_dir, config=config
            ),
        )
    except GateCancellation as cancellation:
        if upstream_advanced():
            raise GateCancellation(
                CancelReason.UPSTREAM_ADVANCED, cancellation.unresolved
            ) from cancellation
        if cancellation.reason is not CancelReason.PRECHECK_BUDGET:
            raise
        refused = tuple(gate for gate in trial if gate not in tried_runtime.passed)
        # The deadline can pass after the last gate finished: nothing refused.
        if refused or cancellation.unresolved:
            refusal = TryRunRefusal(
                GateVerdict.CANCELLED,
                refused,
                clock.limit_text()
                + "".join(
                    f"; guard closure unresolved for {item}"
                    for item in cancellation.unresolved
                ),
                record=_write_refused_record(
                    git, repo, head, refused, tried_runtime.output_dir, config=config
                ),
                ended=clock.ended(),
            )
    runs.append(
        GateRun(
            "try-run",
            tried_runtime.output_dir,
            tuple(trial),
            tried_runtime.passed_logs,
            tried_runtime.exit_codes,
        )
    )
    passed = (*passed, *tried_runtime.passed)
    return finish(refusal)

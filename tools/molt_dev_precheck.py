"""Repair a landing, then try it in its lane before the queue takes it.

The queue's runner replays queued lanes onto main and runs each batch's gates
once; one failing lane holds the runner for its whole gate run. ``land``
therefore does two things in the lane first.

1. **Repair.** The lane's own proof plan declares the mechanical repairs its
   read-only gates ask for (``repair``: encoding pins and formatting).
   ``repair_landing`` applies them against the merge base and commits what
   they change as one commit. Repairs have no deadline: they sit outside the
   try-run budget. Generators are not a repair (``tools/generators.py check``
   runs at postsubmit).
2. **Precheck.** ``precheck_landing`` runs the static gates (toolchains within
   ``PRECHECK_TOOLCHAINS``, not a pytest session) and the try run: the
   dependency graph's test cohorts (changed tests and their direct readers) and
   the gates of ``precheck = true`` rules (changed-crate Clippy), within
   ``PRECHECK_BUDGET``. A failure stops ``land`` before it queues anything.
   The static gates run to their verdict without a deadline; the budget
   clock starts with the try run and refuses whatever has not finished when
   it runs out, naming each refused gate, as a disk-capacity refusal does;
   the batch still runs every selected gate.

Chromium's commit queue and Google's TAP run a fast presubmit of the affected
targets before the merge, as Zuul runs its check pipeline before its gate
pipeline. Other Cargo builds, compiled programs and the rules' curated pytest
cohorts stay with the batch.
"""

from __future__ import annotations

from typing import TYPE_CHECKING

import json
import time
from collections.abc import Callable, Sequence
from dataclasses import dataclass, field, replace
from enum import StrEnum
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
    SelectedGate,
    select_landing_gates,
)
from tools.molt_dev_gates import (
    CancelReason,
    GateCancellation,
    GateRuntime,
    TryRunClock,
    admit_selected_output_capacity,
    concurrent_gate_limit,
    display,
    gate_time_summary,
    run_selected_gates,
)

REPAIR_SUBJECT = "Apply the landing repairs the read-only gates ask for"


if TYPE_CHECKING:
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
                lambda arguments: git._run(arguments, check=False)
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


class RefusalReason(StrEnum):
    """Why the try run left gates to the queue's batch."""

    BUDGET = "budget"
    DISK_CAPACITY = "disk capacity"


@dataclass(frozen=True)
class TryRunRefusal:
    """The try-run gates the precheck did not finish, and why."""

    reason: RefusalReason
    gates: tuple[SelectedGate, ...]
    detail: str
    # The refused gates as a landing executor record (tools/trunk_landing.py
    # --record): a rerun prepares each gate's interpreter and toolchains
    # exactly as the landing does, so no caller names an interpreter.
    record: Path | None = None


@dataclass(frozen=True)
class GateRun:
    """One executed phase with the passing attempts' stdout locations."""

    phase: str  # "static" or "try-run"
    output_dir: Path
    gates: tuple[SelectedGate, ...]
    passed_logs: dict[str, Path] = field(default_factory=dict)
    exit_codes: dict[str, int | None] = field(default_factory=dict)
    failure: str | None = None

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
    # A deferral is not a failure; a red failure among them still blocks
    # through ``red_failures_left``, which reads ``passed``.
    deferred: tuple[Deferred, ...] = ()

    @property
    def complete(self) -> bool:
        return self.refusal is None

    @property
    def failed(self) -> bool:
        passed = set(self.passed)
        return any(gate not in passed for run in self.runs for gate in run.gates)

    def report(self) -> str:
        assert self.refusal is not None
        return (
            f"precheck try run refused by {self.refusal.reason.value}: "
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


def merge_precheck(first: PrecheckResult, later: PrecheckResult) -> PrecheckResult:
    """One landing's precheck after a later run on the same tree: its gates
    and logs join the receipt, and the later run's refusal, if any, stands."""
    return replace(
        first,
        passed=(*first.passed, *later.passed),
        refusal=later.refusal,
        runs=(*first.runs, *later.runs),
        seconds=(*first.seconds, *later.seconds),
        deferred=tuple(dict.fromkeys((*first.deferred, *later.deferred))),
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
                for node, test in junit_results(report).items()
                if test.outcome is PytestOutcome.FAILED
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


def _farm_wait(repo: Path, gates: Sequence[SelectedGate]) -> str | None:
    """Why the farm's best host would queue ``gates`` (no slot, or no room
    beyond the busy slots' declared growth), or None if it admits them now."""
    from tools.cross_run import FarmPurpose
    from tools.trunk_landing import place_run

    selected, placement = place_run(repo, FarmPurpose.PRECHECK, gates)
    facts = placement["candidates"][selected]
    if facts.get("wait_target"):
        return f"{selected}: no free slot or room beyond the busy slots"
    if facts.get("wait_resources"):
        return f"{selected}: memory is committed to other work"
    return None


def precheck_landing(
    git,
    repo: Path,
    *,
    head: str,
    upstream: str,
    session_id: str,
    budget: PrecheckBudget | None = None,
    static_only: bool = False,
    carry_prior: (
        Callable[[list[SelectedGate]], tuple[list[SelectedGate], list[dict]]] | None
    ) = None,
    proven: Callable[[SelectedGate], bool] | None = None,
    upstream_advanced: Callable[[], bool] = lambda: False,
    keep_going: bool = False,
    stop_the_line: bool = False,
    run_only: tuple[SelectedGate, ...] | None = None,
) -> PrecheckResult:
    """Run ``head``'s static gates, then its try run within ``budget``.

    When ``upstream_advanced`` turns true, the running gates stop and
    ``GateCancellation(UPSTREAM_ADVANCED)`` propagates (``land --fast``).

    ``static_only`` stops after the static gates. ``land --fast`` passes
    ``FAST_LANDING_BUDGET`` and pushes only a complete result. ``carry_prior``
    returns the gates to execute and the earlier passing records admitted for
    reuse. Static gates always run unless ``proven`` accepts them:
    ``proven`` names the gates the consumer gate's receipt already ran on
    this exact tree, static or try-run, and the precheck skips them.

    ``stop_the_line`` (``land --fast``) refuses before any gate when main's
    post-submit is red and this tree's runnable gates leave a failure unrun:
    a failed gate this host cannot run, or a test no runnable gate names.
    ``run_only`` runs those gates instead of the selection, under the same
    policy and environment: ``land --fast`` runs the failures a red verdict
    added during its gates this way, on the same tree.

    ``keep_going`` (``land --fast --keep-going``) runs every selected gate
    here: pytest cohorts without ``--maxfail=1``, no result cache, no
    isolate-and-retry, and a failure returns instead of raising; the gates
    that did not pass are the run's gates missing from ``passed``.

    The gates, their toolchains and their environment come from the same
    authorities ``integrate`` uses (``select_landing_gates``, ``prepare``,
    ``gate_environment``); only the selection differs. A red fast landing
    bounds each static gate with its try-run budget so independent static
    gates can finish after a closed timeout. The budget clock starts with the
    try run. A failing gate
    raises ``GateFailure`` and nothing is queued. For a red landing, host
    admission consumes the try-run budget. A budget or disk-capacity refusal
    names the gates it left to the batch. ``budget`` defaults to the policy's
    ``PRECHECK_BUDGET``.
    """
    drv = _driver()
    from tools.molt_dev_queue import queue_paths, recent_postsubmit_failures
    from tools.cross_run import FarmPurpose
    from tools.trunk_landing import farm_platform

    farm_host = (
        None
        if static_only or (keep_going and not stop_the_line)
        else farm_platform(repo, FarmPurpose.PRECHECK)
    )
    budget = budget or molt_dev_policy.PRECHECK_BUDGET
    base = merge_base(head, upstream, run_git=lambda args: git._run(args).stdout)
    recent = molt_dev_policy.live_red_tests(
        git, head, recent_postsubmit_failures(queue_paths(repo))
    )
    policy, config, touched, gates, _matched = select_landing_gates(
        git,
        repo,
        head,
        base,
        extra=[],
        recent_failures=recent,
        fail_fast=not keep_going,
        execution_os=farm_host,
    )
    # The same selection object that chose the gates (GateConfig memoizes it).
    postsubmit_only = molt_dev_policy.left_to_postsubmit(
        config.graph_selection(touched, recent_failures=recent), gates
    )
    red_landing = keep_going and stop_the_line
    selected = [
        gate
        for gate in gates
        if (gate.precheck or red_landing) and (gate.static or not static_only)
    ]
    outside_precheck = tuple(gate for gate in gates if gate not in selected)
    if run_only is not None:
        from tools.landing_receipt import LandingBackendCargoProfile

        profile = LandingBackendCargoProfile.RELEASE
        selected = molt_dev_policy.with_backend_prebuild(
            [gate.bind_backend_profile(profile) for gate in run_only],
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
        if static_only
        else f"precheck in the lane ({len(selected)} of {len(gates)} selected gate(s), "
        f"{tried} of them the try run within {budget.seconds:.0f} s; "
        "the queue's batch runs every gate)"
    )
    if not selected:
        return PrecheckResult(
            (),
            None,
            budget,
            outside_precheck=outside_precheck,
            carried=carried,
            postsubmit_only=postsubmit_only,
        )
    drv._assert_integration_source(git, head)
    from molt.disk_capacity import DiskCapacityError

    baseline = drv.gate_environment(repo, session_id=session_id)
    prepared = config.prepare(
        selected,
        baseline=baseline,
        prepare_python=lambda environment, needed: drv.prepare_gate_environment(
            repo, environment, requires_python=needed
        ),
    )
    runnable = prepared.runnable()
    if stop_the_line and not keep_going:
        from tools.molt_dev_queue import main_red_failures

        left = molt_dev_policy.red_failures_left(
            git, head, main_red_failures(queue_paths(repo)), [*runnable, *skipped]
        )
        if left:
            raise CandidateFailure(
                f"main's post-submit is red and this host cannot run {len(left)} "
                "of its failure(s) on this landing: "
                + ", ".join(failure.name for failure in left)
                + ". Land a fix or a revert where they run; no gate ran."
            )
    static = [gate for gate in runnable if gate.static]
    trial = [gate for gate in runnable if not gate.static]
    from molt.dx import RunContext

    for context in prepared.environments.values():
        RunContext(repo).materialize_environment(
            context.environment, protected_python_root=context.python_root
        )

    def runtime(kind: str, **options):
        drv._assert_integration_source(git, head)
        return drv._gate_runtime(
            git,
            head,
            repo=repo,
            policy=policy,
            config=config,
            environments=prepared.environments,
            progress=drv._IntegrationProgress(),
            toolchains=prepared.fingerprints,
            receipt_kind=kind,
            deferred=prepared.deferred,
            **options,
        )

    def run(gates: list[SelectedGate], gate_runtime: GateRuntime) -> None:
        try:
            run_selected_gates(
                gates,
                gate_runtime,
                gate_seconds,
                host_limit=lambda: concurrent_gate_limit(),
                keep_going=keep_going,
            )
        except CandidateFailure as failure:
            if not keep_going or (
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
            gate_timeout=budget.seconds if red_landing else None,
        ),
        retry_failures=not keep_going,
    )
    if static:
        run(static, checked)
    passed = tuple(checked.passed)
    runs = (
        [GateRun("static", checked.output_dir, tuple(static), {}, checked.exit_codes)]
        if static
        else []
    )

    def seconds() -> tuple[tuple[str, float], ...]:
        return tuple((shown, elapsed) for elapsed, shown in gate_seconds)

    if not trial:
        _say(gate_time_summary(gate_seconds))
        return PrecheckResult(
            passed,
            None,
            budget,
            tuple(runs),
            seconds(),
            outside_precheck=outside_precheck,
            carried=carried,
            postsubmit_only=postsubmit_only,
            deferred=tuple(prepared.deferred),
        )
    if farm_host:
        # The farm host runs every try-run gate its OS can admit on the exact
        # commit and returns its gate logs in the same layout. A gate bound only
        # to this host's portability cells (a Mac cell) runs here after it, as
        # an execution platform routes each action (Bazel). Merge, receipt and
        # push stay here (docs/design/trunk_loop.md, "Opt-in remote landing
        # gates").
        from tools.trunk_landing import run_remote, run_remote_keep_going

        farm_foreign = config.foreign_cells(farm_host)
        remote = [gate for gate in trial if config.runs_on(gate, farm_foreign)]
        if remote and (wait := _farm_wait(repo, remote)) is not None:
            # 2026-12-13: a precheck waited 39.5 minutes for room a 2.5-hour
            # postsubmit held, then failed a 7.4 s test. What this host can
            # run runs here; only gates bound to the farm's OS wait for it.
            here = config.foreign_cells()
            remote = [gate for gate in remote if not config.runs_on(gate, here)]
            choice = FarmQueued.SPLIT if remote else FarmQueued.RUN_HERE
            _warn(f"farm queued ({wait}): {choice.value}, {len(remote)} gate(s) wait")
        trial = [gate for gate in trial if gate not in remote]
        if remote:
            drv._assert_integration_source(git, head)
            runner = run_remote_keep_going if keep_going else run_remote
            farm = runner(
                repo,
                head,
                remote,
                config=config,
                purpose=FarmPurpose.PRECHECK,
            )
            gate_seconds.extend(farm.seconds)
            ran = tuple(
                remote[index]
                for index in farm.order or range(len(remote))
                if index not in farm.deferred
            )
            remote_passed = (
                tuple(remote[o] for o in farm.passed)
                if farm.failure is not None
                else ran
            )
            logs = {
                display(gate.command): farm.log(index)
                for index, gate in enumerate(remote)
                if gate.changed_differential and gate in remote_passed
            }
            runs.append(GateRun("try-run", farm.logs, ran, logs, failure=farm.failure))
            passed = (*passed, *remote_passed)
            # Gates whose toolchains the farm could not admit run here.
            trial = [*trial, *(remote[o] for o in farm.deferred)]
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
            _say(gate_time_summary(gate_seconds))
            return PrecheckResult(
                passed,
                None,
                budget,
                tuple(runs),
                seconds(),
                outside_precheck=outside_precheck,
                carried=carried,
                postsubmit_only=postsubmit_only,
                deferred=tuple(prepared.deferred),
            )
    # Only the capacity verdict is a refusal; any other fault stays a fault.
    cargo_outputs = config.cargo_outputs(prepared.environments, trial)
    try:
        capacity = admit_selected_output_capacity(cargo_outputs, prepared.environments)
    except DiskCapacityError as exc:
        result = PrecheckResult(
            passed,
            TryRunRefusal(RefusalReason.DISK_CAPACITY, tuple(trial), str(exc)),
            budget,
            tuple(runs),
            seconds(),
            outside_precheck=outside_precheck,
            carried=carried,
            postsubmit_only=postsubmit_only,
            deferred=tuple(prepared.deferred),
        )
        _warn(result.report())
        return result
    clock = TryRunClock(
        f"landing try run ({git.short(head)})",
        budget.seconds,
        bound_admission=red_landing,
    )
    tried_runtime = replace(
        runtime(
            "try-run",
            cargo_outputs=cargo_outputs,
            capacity_requirements=capacity,
            cancelled=lambda: clock.expired() or upstream_advanced(),
            cancel_reason=CancelReason.PRECHECK_BUDGET,
        ),
        try_run=clock,
        retry_failures=not keep_going,
    )
    refusal = None
    try:
        run(trial, tried_runtime)
    except DiskCapacityError as exc:
        refused = tuple(gate for gate in trial if gate not in tried_runtime.passed)
        refusal = TryRunRefusal(
            RefusalReason.DISK_CAPACITY,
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
        if refused:
            refusal = TryRunRefusal(
                RefusalReason.BUDGET,
                refused,
                f"{budget.seconds:.0f} s ran out after {clock.elapsed():.0f} s of try run"
                + "".join(
                    f"; guard closure unresolved for {item}"
                    for item in cancellation.unresolved
                ),
                record=_write_refused_record(
                    git, repo, head, refused, tried_runtime.output_dir, config=config
                ),
            )
    _say(gate_time_summary(gate_seconds))
    runs.append(
        GateRun(
            "try-run",
            tried_runtime.output_dir,
            tuple(trial),
            tried_runtime.passed_logs,
            tried_runtime.exit_codes,
        )
    )
    result = PrecheckResult(
        (*passed, *tried_runtime.passed),
        refusal,
        budget,
        tuple(runs),
        seconds(),
        outside_precheck=outside_precheck,
        carried=carried,
        postsubmit_only=postsubmit_only,
        deferred=tuple(prepared.deferred),
    )
    if refusal is not None:
        _warn(result.report())
    return result

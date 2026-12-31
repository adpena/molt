"""`molt_dev.py land --fast`: test and publish an enrolled branch (HF-701).

The command merges main into a managed lane and runs the static gates and
the selected try run, including direct-reader pytest cohorts. Postsubmit
owns changed-crate Clippy and changed-crate library tests.
The command writes a landing receipt, then pushes one landing commit whose text the
receipt generates, with ``--force-with-lease=refs/heads/main:<base>``. A main
that moved is merged; the static gates and the try-run gates the move can
affect run again, and the receipt carries the rest from the earlier base.
Landings try in parallel and publish one at a time; the last attempt holds
the integration lock throughout. See docs/design/landing_queue.md, "Parallel
tries" and section 9.
"""

from __future__ import annotations

import argparse
import os
import shutil
import sys
import tempfile
import threading
import time
from contextlib import ExitStack, nullcontext
from datetime import UTC, datetime
from enum import StrEnum
from functools import partial
from pathlib import Path
from types import ModuleType
from dataclasses import dataclass, field
from typing import TYPE_CHECKING, assert_never
from collections.abc import Callable, Sequence

from tools import landing_receipt
from tools.cross_run import HostOS
from tools.driver_errors import (
    EXIT_FAIL,
    EXIT_OK,
    CandidateFailure,
    DriverError,
    GateStopped,
    StopReason,
)
from tools.molt_dev_common import (
    COMMAND_TIMEOUT_EXIT,
    _fail,
    _ok,
    _run_fast_captured_command,
    _say,
    _step,
    _warn,
)

from tools.molt_dev_try_run import WORKER_SLOT_WAIT_S, TryPlace, TryRunClock

if TYPE_CHECKING:
    from tools.molt_dev import Git
    from tools.molt_dev_policy import SelectedGate
    from tools.molt_dev_precheck import PrecheckResult

# A move of main between test and publication costs one more full test. The
# last attempt holds the integration lock, so no local landing can move it.
MAX_ATTEMPTS = 3
# The integration lock's queue is not fair, so its wait needs its own end: the
# one bound of a try's wait. A whole try or a queue batch can hold the lock.
INTEGRATION_LOCK_WAIT_S = WORKER_SLOT_WAIT_S
MAIN_REF = "refs/heads/main"


def _driver() -> ModuleType:
    from tools import molt_dev

    return molt_dev


class FastStage(StrEnum):
    """Where a fast landing was when it stopped."""

    VALIDATE = "validate"
    PROBE = "probe"
    MERGE = "merge"
    REPAIR = "repair"
    PRECHECK = "precheck"
    CATCH_UP = "catch_up"
    PUBLISH = "publish"


@dataclass
class _Progress:
    """The stage a fast landing has reached, and its stop once it stops."""

    started_at: str = field(default_factory=lambda: datetime.now(UTC).isoformat())
    stage: FastStage = FastStage.VALIDATE
    stop_reason: StopReason | None = None
    detail: str = ""

    def stop(self, reason: StopReason, message: str) -> int:
        _fail(message)
        self.stop_reason, self.detail = reason, message
        return EXIT_FAIL


class TryLease(StrEnum):
    """What an attempt holds the integration lock for."""

    PUBLICATION = "publication"
    WHOLE_TRY = "whole-try"


@dataclass(frozen=True, slots=True)
class LostRace:
    """Main moved from the tested ``base`` to ``main`` before this attempt
    published. ``receipt`` is its finished try's, if the try finished."""

    base: str
    main: str
    stage: FastStage
    receipt: dict | None = None


@dataclass(frozen=True, slots=True)
class Landed:
    """An attempt published ``commit``. What follows needs no integration lock."""

    commit: str


@dataclass(frozen=True, slots=True)
class Attempt:
    """One try of a landing, after the races it lost."""

    number: int
    lease: TryLease
    lost: tuple[LostRace, ...] = ()

    @classmethod
    def after(cls, lost: Sequence[LostRace], *, one_base: bool) -> Attempt:
        """``one_base``: the landing's proof names its base, so a lost race
        would void it."""
        number = len(lost) + 1
        whole = one_base or number == MAX_ATTEMPTS
        return cls(
            number,
            TryLease.WHOLE_TRY if whole else TryLease.PUBLICATION,
            tuple(lost),
        )

    @property
    def tested(self) -> dict | None:
        """The last finished try. A later attempt reruns only the try-run
        gates that main's move since its base can affect."""
        return next(
            (race.receipt for race in reversed(self.lost) if race.receipt), None
        )

    def record(self) -> dict[str, object]:
        return {
            "number": self.number,
            "lease": self.lease.value,
            "lost": [
                {"base": race.base, "main": race.main, "stage": race.stage.value}
                for race in self.lost
            ],
        }


def cmd_land_fast(args: argparse.Namespace) -> int:
    """Land, and record a landing's stop in the queue's results: one row with
    its time, stage and reason class. A report or a test run records nothing."""
    progress = _Progress()
    landing = not (args.no_push or args.dry_run or args.keep_going)
    try:
        subject = (args.subject or "").strip()
        if getattr(args, "owner_approval", None) is not None and (
            not landing or getattr(args, "candidate_controller", False)
        ):
            raise DriverError("owner approval requires a live pinned landing")
        if args.keep_going and not args.no_push:
            raise DriverError("--keep-going reports and never lands: add --no-push")
        if landing and not subject:
            raise DriverError(
                "land --fast needs --subject: the landing commit's first line"
            )
        repo = Path(args.repo).resolve()
        with ExitStack() as tries, ExitStack() as checkout:
            if not args.dry_run:
                checkout.enter_context(_driver().landing_checkout_lease(repo))
                tries.enter_context(_driver().landing_try_lease(repo))
            code = _land_fast(args, progress, subject, checkout, landing=landing)
    except DriverError as exc:
        if landing:
            reason = (
                StopReason.CANDIDATE
                if isinstance(exc, CandidateFailure)
                else exc.reason
                if isinstance(exc, GateStopped)
                else StopReason.REFUSED
            )
            _record_stop(Path(args.repo), progress, reason, str(exc))
        raise
    if landing and progress.stop_reason is not None:
        _record_stop(Path(args.repo), progress, progress.stop_reason, progress.detail)
    return code


def _record_stop(
    repo: Path, progress: _Progress, reason: StopReason, detail: str
) -> None:
    from tools.molt_dev_queue import (
        LandingRequest,
        LandingStatus,
        queue_paths,
        record_result,
    )

    try:
        git = _driver().Git(repo.resolve())
        head = git.head_sha()
        stamp = datetime.now(UTC).strftime("%Y%m%dT%H%M%S%fZ")
        request = LandingRequest(
            id=f"{stamp}-{head[:12]}",
            head=head,
            worktree=str(repo.resolve()),
            branch=git.symbolic_head(),
            enqueued_at=progress.started_at,
        )
        record_result(
            queue_paths(repo),
            request,
            status=LandingStatus.STOPPED,
            detail=detail,
            stop=(progress.stage, reason),
        )
    except (DriverError, OSError) as exc:
        _warn(f"the stop ({progress.stage}, {reason}) was not recorded: {exc}")


class FirstLaunchCheck(StrEnum):
    """What this host's OS does to an executable file at its first launch.

    A landing's gates launch many newly written executables. Where the OS
    assesses each one first, a stalled assessment fails healthy gates an hour
    in (HF-780, HF-1059). A host whose OS has no such check states NONE.
    """

    SYSPOLICY = "macOS syspolicyd assessment"
    DEFENDER = "Windows Defender scan"
    NONE = "none"


def host_first_launch_check(host_os: HostOS | None = None) -> FirstLaunchCheck:
    """The check of the OS that executes the gates: ``host_os`` is an
    inventory host's OS (tools/cross_hosts.toml); None is this host. The
    match is exhaustive: a new OS must state its check."""
    if host_os is None:
        from molt.native_target import resolve_native_target_spec

        host_os = HostOS(resolve_native_target_spec(None).os)
    match host_os:
        case HostOS.MACOS:
            return FirstLaunchCheck.SYSPOLICY
        case HostOS.WINDOWS:
            return FirstLaunchCheck.DEFENDER
        case HostOS.LINUX:
            return FirstLaunchCheck.NONE
        case _:
            assert_never(host_os)


# A fresh interpreter copy starts in 0.4-0.5 s on a clear Mac; stalled first
# launches took 82-206 s on 2026-12-06.
FIRST_LAUNCH_LIMIT_SECONDS = 10.0


def _launch_fresh_copy(interpreter: Path) -> tuple[int, float, str]:
    """Copy ``interpreter`` to a new path, launch the copy once and delete it.
    ``-V`` exits before the interpreter looks for its standard library, which
    is not beside the copy."""
    with tempfile.TemporaryDirectory(prefix="molt-first-launch-") as scratch:
        fresh = Path(scratch) / interpreter.name
        shutil.copy(interpreter, fresh)
        started = time.monotonic()
        launched = _run_fast_captured_command(
            [str(fresh), "-I", "-S", "-V"], timeout=FIRST_LAUNCH_LIMIT_SECONDS
        )
        seconds = time.monotonic() - started
    return launched.returncode, seconds, launched.stderr.strip()


def refuse_first_launch_stall(check: FirstLaunchCheck, interpreter: Path) -> None:
    """One probe before the first gate: refuse to start while this host
    stalls the first launch of a new executable."""
    if check is FirstLaunchCheck.NONE:
        _say("    first-launch probe: this host has no first-launch check")
        return
    returncode, seconds, stderr = _launch_fresh_copy(interpreter)
    if returncode == COMMAND_TIMEOUT_EXIT or seconds > FIRST_LAUNCH_LIMIT_SECONDS:
        raise DriverError(
            f"a fresh copy of {interpreter} did not start within "
            f"{FIRST_LAUNCH_LIMIT_SECONDS:.0f} s ({seconds:.1f} s measured): the "
            f"{check.value} of new executables is stalled (HF-1059), so gates that "
            "launch fresh executables would time out. Nothing ran; land again "
            "when the probe is clear."
        )
    if returncode != 0:
        raise DriverError(
            f"the first-launch probe of {interpreter} exited {returncode}: {stderr}"
        )
    _ok(f"first-launch probe: {seconds:.2f} s ({check.value})")


def controller_repair_hint(git: Git, base: str, head: str, controller: str) -> str:
    """On a red main, name the controller bootstrap when main's pinned
    controller judged a change to its own sources: that controller cannot
    run the change's repair (docs/design/landing_queue.md, "A pinned
    controller"). Never automatic: the integrator approves each use."""
    if not controller.startswith("pinned:"):
        return ""
    from tools.controller_source import CONTROLLER_PATHS
    from tools.git_identity import changed_paths

    touched = [
        path
        for path in changed_paths(base, head, run_git=lambda a: git._run(a).stdout)
        if any(path == root or path.startswith(f"{root}/") for root in CONTROLLER_PATHS)
    ]
    if not touched:
        return ""
    return (
        f" This change touches controller sources ({touched[0]}"
        + (f" and {len(touched) - 1} more" if len(touched) > 1 else "")
        + ") and main's pinned controller judged it. If the change repairs the "
        "controller, the integrator may approve one landing with "
        "--candidate-controller (docs/design/landing_queue.md, "
        '"A pinned controller").'
    )


def _receipt_for(
    precheck,
    *,
    base: str,
    tree: str,
    head: str,
    controller: str | None,
    started_at: str,
    failures: Sequence[str] = (),
    red: dict[str, object] | None = None,
    forced: dict[str, object] | None = None,
    attempt: Attempt | None = None,
) -> dict:
    from tools.molt_dev_gates import display, programs_passed_at_one_job

    if not failures and not all(item.unanswered for item in precheck.deferred):
        raise DriverError("cannot certify a landing with unplaced gates")
    seconds = dict(precheck.seconds)
    passed = set(precheck.passed)
    gates = [
        landing_receipt.gate_record(
            phase=run.phase,
            command=display(gate.command),
            seconds=seconds.get(display(gate.command)),
            log=run.log(gate),
            backend_profile=gate.backend_profile,
            passed_at_one_job=programs_passed_at_one_job(gate, run.log(gate)),
        )
        for run in precheck.runs
        for gate in run.gates
        if gate in passed
    ]
    gates.extend(precheck.carried)
    outside = [display(gate.command) for gate in precheck.outside_precheck]
    return landing_receipt.build_receipt(
        mode="fast",
        base=base,
        tree=tree,
        tested_commit=head,
        controller=controller,
        started_at=started_at,
        gates=gates,
        deferred_to_postsubmit=outside,
        postsubmit_only=precheck.postsubmit_only,
        deferred=[
            f"deferred: {item.owner or 'no proof cell'}: {display(item.command.command)}"
            + (
                f" (unproven: no answer from {', '.join(m.name for m in item.missing)})"
                if item.unanswered
                else ""
            )
            for item in precheck.deferred
        ],
        status=(
            landing_receipt.ReceiptStatus.FAILED
            if failures
            else landing_receipt.ReceiptStatus.FORCED
            if forced
            else landing_receipt.ReceiptStatus.PASSED_ON_RED
            if red
            else landing_receipt.ReceiptStatus.PASSED
        ),
        failures=failures,
        admission=precheck.clock.record(),
        attempt=attempt.record() if attempt else None,
        red=red,
        forced={**forced, "not_compared": outside} if forced else None,
    )


def _changed(git: Git, old: str, new: str) -> list[str]:
    from tools.git_identity import changed_paths

    return changed_paths(old, new, run_git=lambda args: git._run(args).stdout)


def _interaction_rerun(
    git: Git,
    repo: Path,
    *,
    head: str,
    lane_paths: list[str],
    tested_base: str,
    base: str,
) -> Callable[[SelectedGate], bool]:
    """Which try-run gates main's move ``tested_base`` -> ``base`` can affect.

    A gate the lane passed on ``tested_base`` keeps its verdict on ``base``
    unless the move can change it: a pytest cohort that names a test file the
    move's own selection also runs, or a Cargo gate when the
    reverse-dependency closures of the lane's and the move's paths share a
    package (or either reaches the whole workspace or the toolchain). Any
    other try-run gate reruns. Chromium's commit queue and TAP make the same
    trade; postsubmit runs everything.
    """
    from tools.cargo_reach import Workspace, reach
    from tools.proof_plan import CargoTargetAccess
    from tools.molt_dev_policy import select_landing_gates
    from tools.molt_dev_queue import queue_paths, recent_postsubmit_failures

    moved_paths = _changed(git, tested_base, base)
    if not moved_paths:
        _say(
            f"    main moved {git.short(tested_base)} -> {git.short(base)} with no path; nothing reruns"
        )
        return lambda gate: False
    _policy, _config, _touched, moved_gates, _matched = select_landing_gates(
        git,
        repo,
        head,
        tested_base,
        extra=[],
        recent_failures=recent_postsubmit_failures(queue_paths(repo)),
        trigger_paths=moved_paths,
    )
    moved_tests = {
        target for gate in moved_gates if gate.pytest for target in _pytest_files(gate)
    }
    cargo: list[bool] = []  # computed on the first Cargo gate

    def cargo_interacts() -> bool:
        if not cargo:
            workspace = Workspace.load(repo)
            lane, moved = reach(workspace, lane_paths), reach(workspace, moved_paths)
            cargo.append(
                lane.whole_workspace
                or moved.whole_workspace
                or lane.toolchain
                or moved.toolchain
                or bool(lane.packages & moved.packages)
                or bool(lane.projects & moved.projects)
            )
            _say(
                f"    main moved {git.short(tested_base)} -> {git.short(base)}: Cargo reach "
                + (
                    "shared; Cargo gates rerun"
                    if cargo[0]
                    else "disjoint; Cargo gates carried"
                )
            )
        return cargo[0]

    def rerun(gate: SelectedGate) -> bool:
        if gate.pytest:
            # Cohorts merge files by their worker envelope, so two selections
            # can share a file under different cohort commands.
            return not moved_tests.isdisjoint(_pytest_files(gate))
        # A Cargo gate's verdict can change only through a package both
        # reverse-dependency closures reach (a package it builds depends on
        # both changes), so disjoint closures carry it.
        if gate.cargo_target_access is not CargoTargetAccess.NONE:
            return cargo_interacts()
        return True

    return rerun


def _pytest_files(gate: SelectedGate) -> set[str]:
    """The test files a pytest gate names (a node id counts as its file)."""
    command = gate.command
    words = command.split() if isinstance(command, str) else list(command)
    return {
        word.partition("::")[0]
        for word in words
        if isinstance(word, str) and word.startswith("tests/")
    }


def _gate_identity(command: str) -> str:
    """A gate's shown command without its ``--base`` binding: the same gate
    on another base of main."""
    words = command.split()
    kept, skip = [], False
    for word in words:
        if skip:
            skip = False
            continue
        if word == "--base":
            skip = True
            continue
        kept.append(word)
    return " ".join(kept)


def split_carried(
    gates: list[SelectedGate],
    prior: dict,
    rerun: Callable[[SelectedGate], bool],
) -> tuple[list[SelectedGate], list[dict]]:
    """The gates to run on the new base, and the prior receipt's records the
    rest carry.

    A gate is carried only when the prior receipt passed the same gate (its
    command less its ``--base``) outside the static phase and ``rerun`` says
    main's move cannot change its verdict. A gate using a backend product
    also requires the same recorded Cargo profile.
    """
    from tools.molt_dev_gates import display

    if prior.get("status") == landing_receipt.ReceiptStatus.FORCED:
        return gates, []
    passed = {
        (_gate_identity(str(record["command"])), record.get("backend_profile")): record
        for record in prior["gates"]
        if record["phase"] != "static"
    }
    run: list[SelectedGate] = []
    carried: list[dict] = []
    for gate in gates:
        record = passed.get(
            (_gate_identity(display(gate.command)), gate.backend_profile)
        )
        if record is None or gate.static or gate.changed_differential or rerun(gate):
            run.append(gate)
        else:
            carried.append({"carried_from_base": prior["base"], **record})
    return run, carried


def _moved_main(git: Git, remote: str, branch: str, base: str) -> str | None:
    """The remote's main, fetched, when it is no longer ``base``."""
    if git.remote_head(remote, branch) == base:
        return None
    current = git.fetch_commit(remote, branch)
    if current == base:
        return None
    _warn(f"{remote}/{branch} moved {git.short(base)} -> {git.short(current)}")
    return current


def _publish(
    git,
    *,
    remote: str,
    branch: str,
    base: str,
    head: str,
    tree: str,
    receipt: dict,
    subject: str,
    common_dir: Path,
) -> str | LostRace:
    """Publish this exact candidate against the tested base using Git's lease.

    The repository lease serializes local writers. Git checks the remote
    base again because another repository can still advance it.
    Return the published commit, or the lost race if main moved.
    """
    _driver()._assert_integration_source(git, head)
    if (moved := _moved_main(git, remote, branch, base)) is not None:
        return LostRace(base, moved, FastStage.PUBLISH, receipt)
    if head != receipt["tested_commit"] and head in receipt["commits"]:
        landing = head  # an earlier run's unpublished landing commit
    else:
        message = landing_receipt.commit_message(subject, receipt)
        committed = git._run(
            ["commit", "--quiet", "--allow-empty", "-F", "-"],
            check=False,
            input_text=message,
        )
        landing = git.head_sha()
        shape = git._run(
            ["rev-parse", "HEAD^{tree}", "HEAD^@"], check=False
        ).stdout.split()
        if committed.returncode != 0 or shape != [tree, head]:
            if landing != head:
                git._run(["reset", "--quiet", "--keep", head])
            raise DriverError(
                "the landing commit failed or changed the tested tree or parent; "
                f"the lane is back at {git.short(head)}:\n"
                f"{committed.stdout.strip()}\n{committed.stderr.strip()}"
            )
    _step(
        f"push {git.short(landing)} to {remote}/{branch} with the lease on {git.short(base)}"
    )
    with landing_receipt.publication(common_dir, receipt, commit=landing):
        pushed = git._run(
            [
                "push",
                f"--force-with-lease={MAIN_REF}:{base}",
                remote,
                f"{landing}:{MAIN_REF}",
            ],
            check=False,
        )
    if pushed.returncode != 0:
        _warn(
            f"git push exited {pushed.returncode}; reading the remote instead "
            f"(hazard 2)\n{pushed.stdout.strip()}\n{pushed.stderr.strip()}"
        )
    observed = git.remote_head(remote, branch)
    if observed is not None and observed != base:
        current = git.fetch_commit(remote, branch)
        if git.is_ancestor(landing, current):
            _ok(f"confirmed: {remote}/{branch} contains {git.short(landing)}")
            return landing
        if observed == landing or pushed.returncode == 0:
            raise DriverError(
                f"the push reported {git.short(landing)} published, but the "
                f"fetched {remote}/{branch} does not contain it; "
                "investigate before landing again"
            )
    if observed is None:
        raise DriverError(
            f"cannot read {remote} {MAIN_REF} after the push; the landing commit "
            f"{git.short(landing)} is kept; run land --fast again"
        )
    if observed == base:
        raise DriverError(
            f"{remote} still holds {git.short(base)}: the push was refused "
            f"(lease or hook); the landing commit {git.short(landing)} is kept"
        )
    if git.head_sha() == landing:
        git._run(["reset", "--quiet", "--keep", head])
    _warn(f"main moved to {observed[:12]} during the push")
    return LostRace(base, observed, FastStage.PUBLISH, receipt)


def _base_differentials(
    git: Git, base: str, programs: tuple[str, ...]
) -> dict[str, dict]:
    """Only a complete farm run on this base can authorize a pin."""
    from tools import keyed_results
    from tools.molt_dev_queue import queue_paths

    rows = keyed_results.load(queue_paths(git.repo).native_results)
    return {
        key: row
        for key, row in rows.items()
        if row["file"] in programs and row.get("base_commit") == base
    }


def _differential_regressions(
    git: Git, base: str, precheck: PrecheckResult, *, added: frozenset[str]
) -> list[str]:
    """Compare raw outcomes before a resolved pass can authorize publication."""
    from tools import keyed_results
    from tools.molt_dev_gates import gate_logs

    candidate: dict[str, dict] = {}
    for run in precheck.runs:
        for gate in run.gates:
            if gate.changed_differential and gate in precheck.passed:
                path = gate_logs(gate, run.log(gate))["results.jsonl"]
                candidate.update(
                    keyed_results.native_results(
                        path, set(gate.differential_programs), require_passes=True
                    )
                )
    # A newly admitted program has no keyed observation on the base.
    candidate = {key: row for key, row in candidate.items() if row["file"] not in added}
    if not candidate:
        return []
    # Neither rule can reject an unpinned pass.
    programs = tuple(
        sorted(
            {
                row["file"]
                for row in candidate.values()
                if row["raw_status"] != keyed_results.PASS
                or row.get("expect_molt_fail")
            }
        )
    )
    prior = _base_differentials(git, base, programs) if programs else {}
    missing = set(programs) - {row["file"] for row in prior.values()}
    if missing:
        raise DriverError(
            f"no keyed differential base at {base[:12]} for {sorted(missing)}"
        )
    return keyed_results.regressions(prior, candidate)


def _land_fast(
    args: argparse.Namespace,
    progress: _Progress,
    subject: str,
    checkout: ExitStack,
    *,
    landing: bool,
) -> int:
    """Attempt the landing until it publishes, stops or has lost its last
    race. ``checkout`` holds the checkout's lease; retirement ends it."""
    drv = _driver()
    from tools.molt_dev_controller import integration_controller
    from tools.molt_dev_lanes import validate_lane_handoff
    from tools.molt_dev_policy import FAST_LANDING_BUDGET
    from tools.molt_dev_precheck import (
        PrecheckMode,
        keep_going_report,
        merge_main,
        precheck_landing,
        repair_landing,
    )
    from tools.molt_dev_change_ids import resolve_change_references
    from tools.molt_dev_gates import CancelReason, GateCancellation, GateVerdict

    repo = Path(args.repo).resolve()
    git = drv.Git(repo)
    started = time.monotonic()
    head = drv.require_git_object_id(git.head_sha(), label="landing source")
    drv._assert_integration_source(git, head)
    lane = git.symbolic_head()
    if lane is None:
        raise DriverError("land --fast merges into a branch; this checkout is detached")
    common_dir = drv._git_common_directory(repo)
    if common_dir is None:
        raise DriverError("cannot resolve the Git common directory")
    controller = integration_controller(args)
    if lane.startswith("lane/"):
        # A merged dependency refresh leaves the lane's inputs stale (as `land`).
        for item in validate_lane_handoff(git, lane, repo, head, provision=True):
            if item.provisioned:
                _ok(f"{item.name}: provisioned ({item.seconds:.2f} s)")
    from tools.landing_receipt import LandingBackendCargoProfile
    from tools.landing_verdicts import (
        Decision,
        DifferentialChanges,
        Outcome,
        compare_selection,
        needs_comparison,
    )
    from tools.molt_dev_queue import (
        follow_main,
        main_health_report,
        main_unproven_report,
        queue_paths,
    )

    for report in (main_health_report, main_unproven_report):
        if (line := report(queue_paths(repo))) is not None:
            _warn(line)
    session_id = os.environ.get("MOLT_SESSION_ID", "devtool")
    if not args.dry_run:
        # The host that executes the try run decides: precheck_landing sends
        # it to the PRECHECK platform. The scheduler chooses a host only
        # after the gates are known. Gates that stay here under a farm
        # host (this host's cells, farm deferrals) probe before they start
        # (molt_dev_precheck); static gates launch no new executable.
        from tools.cross_run import FarmPurpose
        from tools.trunk_landing import farm_platform

        farm = None if args.keep_going else farm_platform(repo, FarmPurpose.PRECHECK)
        progress.stage = FastStage.PROBE
        for host_os in sorted({e.os for e in farm}) if farm else (None,):
            refuse_first_launch_stall(
                host_first_launch_check(host_os),
                Path(sys.executable).resolve(),
            )

    def try_once(attempt: Attempt, place: TryPlace) -> int | Landed | LostRace:
        """One attempt on the main it reads: the commit it published, the race
        it lost, or the exit code of one that ends without a push."""
        prior = attempt.tested
        _step(
            f"land --fast attempt {attempt.number} of {MAX_ATTEMPTS} [{controller}]"
            f" (integration lock: {attempt.lease})"
        )
        progress.stage = FastStage.MERGE
        base = git.fetch_commit(args.remote, args.branch)
        if attempt.number == 1:
            from tools.molt_dev_queue import _warn_donors

            _warn_donors(git, git.head_sha(), base)
        if args.dry_run:
            return _dry_run(git, repo, head=git.head_sha(), base=base)
        head = merge_main(git, repo, base)
        progress.stage = FastStage.REPAIR
        head = repair_landing(
            git, repo, head=head, upstream=base, session_id=session_id
        )
        head = resolve_change_references(
            git,
            repo,
            base,
            head,
            dry=False,
            assert_source=lambda commit: drv._assert_integration_source(git, commit),
            amend=False,
        )
        tree = git.rev_parse(f"{head}^{{tree}}")
        if not args.keep_going:
            try:
                landing_receipt.refuse_donor_growth(base, head, cwd=repo)
                landing_receipt.require_review(common_dir, base, head, cwd=repo)
            except (OSError, ValueError) as exc:
                raise DriverError(f"landing refused: {exc}") from exc
        approval = None
        prior_digest = None
        if (finding := getattr(args, "owner_approval", None)) is not None:
            try:
                if controller == "candidate":
                    raise ValueError("owner approval needs the pinned controller")
                approval = landing_receipt.OwnerApproval.read(repo, base, head, finding)
                prior_digest = landing_receipt.refusal_proof(
                    common_dir, tree=tree, base=base, reason=approval.reason
                )
            except (OSError, ValueError, TypeError, KeyError) as exc:
                raise DriverError(f"forced landing refused: {exc}") from exc
        receipt = landing_receipt.read_receipt(common_dir, tree=tree, base=base)
        # Reusing a receipt implies main was not red: nothing to discharge.
        if args.keep_going:
            mode = PrecheckMode.DIAGNOSE
        elif approval or needs_comparison(git, base):
            mode = PrecheckMode.REPAIR
        else:
            mode = PrecheckMode.LAND
        if receipt is not None and receipt["deferred"]:
            # Its silent host may answer now. A gate that then fails must not
            # leave an admission that a push by hand still finds.
            landing_receipt.withdraw(common_dir, tree=tree, base=base)
            receipt = None
        if (
            receipt is not None
            and receipt["status"] == landing_receipt.ReceiptStatus.PASSED
            and head in receipt["commits"]
            and mode is PrecheckMode.LAND
            and all(
                gate.get("backend_profile") != LandingBackendCargoProfile.RELEASE
                for gate in receipt["gates"]
            )
        ):
            _ok(
                f"receipt for tree {tree[:12]} on base {base[:12]} lists {git.short(head)}; not testing it again"
            )
        else:
            started_at = datetime.now(UTC).isoformat(timespec="seconds")
            carry_prior = None
            if prior is not None and mode is PrecheckMode.LAND:
                rerun = _interaction_rerun(
                    git,
                    repo,
                    head=head,
                    lane_paths=_changed(git, base, head),
                    tested_base=str(prior["base"]),
                    base=base,
                )
                carry_prior = partial(split_carried, prior=prior, rerun=rerun)

            def carry_proven(
                gates: list[SelectedGate],
            ) -> tuple[list[SelectedGate], list[dict]]:
                # Use the batch's exact-tree consumer admission for statics.
                # Fast try-run results still supply the current red-test proof.
                runnable, consumer_records = drv._consumer_proven_gates(
                    repo, git, head, gates, static_only=True
                )
                if carry_prior is None:
                    return runnable, consumer_records
                runnable, prior_records = carry_prior(runnable)
                return runnable, consumer_records + prior_records

            def gates_on_base(
                *,
                carry_prior: Callable[
                    [list[SelectedGate]], tuple[list[SelectedGate], list[dict]]
                ]
                | None = None,
                request: PrecheckMode,
            ) -> PrecheckResult | LostRace:
                """The precheck of ``head``, stopped at once when main moves
                (the push would refuse it); the next attempt tests the new
                merge."""
                watch = (
                    nullcontext(threading.Event())
                    if args.no_push
                    else drv._watch_landing_base(
                        lambda: git.remote_head(args.remote, args.branch, timeout=5.0),
                        base,
                    )
                )
                try:
                    with watch as advanced:
                        return precheck_landing(
                            git,
                            repo,
                            head=head,
                            upstream=base,
                            session_id=session_id,
                            budget=FAST_LANDING_BUDGET,
                            clock=TryRunClock(
                                f"landing try run ({git.short(head)})",
                                FAST_LANDING_BUDGET.seconds,
                                place=place,
                            ),
                            upstream_advanced=advanced.is_set,
                            carry_prior=carry_prior,
                            request=request,
                            approved_tests=approval.tests if approval else (),
                        )
                except GateCancellation as exc:
                    return lost_during_try(exc)

            def lost_during_try(stopped: GateCancellation | None = None) -> LostRace:
                """The race a stopped try lost. A stop for another reason, or
                one with open custody, stays an error."""
                if stopped is not None and (
                    stopped.reason is not CancelReason.UPSTREAM_ADVANCED
                    or stopped.unresolved
                ):
                    raise stopped
                moved = _moved_main(git, args.remote, args.branch, base)
                _warn("the try stopped with main's move")
                return LostRace(base, moved or base, progress.stage)

            progress.stage = FastStage.PRECHECK
            precheck = gates_on_base(
                request=mode,
                carry_prior=carry_proven if mode is PrecheckMode.LAND else None,
            )
            if isinstance(precheck, LostRace):
                return precheck
            if mode is PrecheckMode.DIAGNOSE:
                # A report, never a landing: no receipt, no push.
                table, failed = keep_going_report(precheck)
                _say(table)
                return (
                    EXIT_FAIL
                    if failed or precheck.verdict is not GateVerdict.PASSED
                    else EXIT_OK
                )

            def record_refusal(detail: str, verdict: Decision) -> Path:
                drv._assert_integration_source(git, head)
                record = _receipt_for(
                    precheck,
                    base=base,
                    tree=tree,
                    head=head,
                    controller=controller,
                    started_at=started_at,
                    failures=(detail,),
                    attempt=attempt,
                )
                if verdict.exhausted_budget:
                    record["comparison_refusal"] = landing_receipt.ApprovalReason.BUDGET
                return landing_receipt.write_receipt(common_dir, record)

            if precheck.verdict not in (GateVerdict.PASSED, GateVerdict.FAILED):
                refusal = precheck.refusal
                # An approved landing keeps the refusal it was approved on.
                if not approval and refusal and refusal.ended:
                    path = record_refusal(
                        refusal.detail,
                        Decision(
                            Outcome.UNDECIDED,
                            exhausted_budget=mode is PrecheckMode.REPAIR
                            and refusal.exhausted_budget,
                        ),
                    )
                    _say(f"The try ended {refusal.ended}; refusal receipt {path}")
                return progress.stop(
                    StopReason.INCOMPLETE,
                    f"land --fast pushes only a complete run; {git.short(head)} is not landed",
                )
            gates = tuple(g for run in precheck.runs for g in run.gates)
            failed_gates = tuple(g for g in gates if g not in precheck.passed)
            programs = DifferentialChanges.between(git, base, head)
            if mode is not PrecheckMode.REPAIR and (loss := programs.loss(gates)):
                return progress.stop(StopReason.CANDIDATE, loss)
            decision = Decision(Outcome.LANDED)
            red = None
            if mode is PrecheckMode.REPAIR:
                try:
                    with (
                        nullcontext(threading.Event())
                        if args.no_push
                        else drv._watch_landing_base(
                            lambda: git.remote_head(
                                args.remote, args.branch, timeout=5.0
                            ),
                            base,
                        )
                    ) as advanced:
                        decision = compare_selection(
                            git,
                            programs=programs,
                            base=base,
                            head=head,
                            session_id=session_id,
                            toolchain_root=precheck.toolchain_root,
                            gates=gates,
                            approval=approval,
                            failed=failed_gates,
                            outputs=(
                                (run.output_dir, run.farm_host) for run in precheck.runs
                            ),
                            parallel_base=precheck.parallel_base,
                            unanswered=tuple(
                                item.command
                                for item in precheck.deferred
                                if item.unanswered
                            ),
                            incomplete=bool(failed_gates)
                            and not all(item.unanswered for item in precheck.deferred),
                            advanced=advanced.is_set,
                            clock=precheck.clock,
                        )
                except GateCancellation as exc:
                    return lost_during_try(exc)
                if advanced.is_set() and decision.outcome is Outcome.UNDECIDED:
                    # The base replay ended with main's move, not with a verdict.
                    return lost_during_try()
                red = decision.red
            place.close()  # The last arm ended. Publication needs no host.
            if approval and not decision.forced:
                return progress.stop(
                    StopReason.RED_MAIN,
                    decision.detail or "missing approved comparison",
                )
            if prior_digest and decision.forced:
                decision.forced["prior_receipt_sha256"] = prior_digest
            if decision.outcome is Outcome.LANDED:
                try:
                    regressions = _differential_regressions(
                        git, base, precheck, added=programs.added
                    )
                except (OSError, ValueError) as exc:
                    raise DriverError(
                        f"unreadable differential evidence: {exc}"
                    ) from exc
                if regressions:
                    return progress.stop(StopReason.CANDIDATE, "\n".join(regressions))
            if failed_gates and red is None and not decision.forced:
                table, _ = keep_going_report(precheck)
                _say(table)
                path = record_refusal(table, decision)
                return progress.stop(
                    StopReason.CANDIDATE,
                    f"{len(failed_gates)} gate(s) failed on a red main; receipt {path}. {decision.detail}"
                    + controller_repair_hint(git, base, head, controller),
                )
            if mode is PrecheckMode.REPAIR and decision.outcome is not Outcome.LANDED:
                if ended := precheck.clock.ended():
                    path = record_refusal(decision.detail, decision)
                    _say(f"The try ended {ended}; refusal receipt {path}")
                return progress.stop(
                    StopReason.RED_MAIN,
                    decision.detail
                    + controller_repair_hint(git, base, head, controller),
                )
            drv._assert_integration_source(git, head)
            receipt = _receipt_for(
                precheck,
                base=base,
                tree=tree,
                head=head,
                controller=controller,
                red=red,
                forced=decision.forced,
                started_at=started_at,
                attempt=attempt,
            )
            path = landing_receipt.write_receipt(common_dir, receipt)
            _ok(f"receipt {path}")
        if args.no_push:
            _ok(
                f"tested {git.short(head)} on {git.short(base)} in "
                f"{time.monotonic() - started:.0f} s; --no-push: nothing published"
            )
            return EXIT_OK
        progress.stage = FastStage.PUBLISH
        whole_try = attempt.lease is TryLease.WHOLE_TRY
        if not whole_try and (
            moved := _moved_main(git, args.remote, args.branch, base)
        ):
            # Already lost: do not wait behind the lock's holder to learn it.
            return LostRace(base, moved, FastStage.PUBLISH, receipt)
        with (
            nullcontext()
            if whole_try
            else drv.integration_lease(repo, wait=True, limit_s=INTEGRATION_LOCK_WAIT_S)
        ):
            landed = _publish(
                git,
                remote=args.remote,
                branch=args.branch,
                base=base,
                head=head,
                tree=tree,
                receipt=receipt,
                subject=subject,
                common_dir=common_dir,
            )
        return landed if isinstance(landed, LostRace) else Landed(landed)

    lost: list[LostRace] = []
    while len(lost) < MAX_ATTEMPTS:
        attempt = Attempt.after(
            lost, one_base=getattr(args, "owner_approval", None) is not None
        )
        with (
            drv.integration_lease(repo, wait=True, limit_s=INTEGRATION_LOCK_WAIT_S)
            if landing and attempt.lease is TryLease.WHOLE_TRY
            else nullcontext(),
            TryPlace() as place,
        ):
            ended = try_once(attempt, place)
        if isinstance(ended, Landed):
            # Each step below holds the lease of the state it moves, so the
            # next publication need not wait for it.
            _ok(f"landed in {time.monotonic() - started:.0f} s")
            follow_main(git, ended.commit, remote=args.remote, branch=args.branch)
            _start_postsubmit(git, args)
            checkout.close()  # Retirement may delete this checkout.
            _retire_landed(repo, lane, args, tip=ended.commit)
            return EXIT_OK
        if not isinstance(ended, LostRace):
            return ended
        lost.append(ended)
    return progress.stop(
        StopReason.MAIN_MOVED,
        f"main moved during each of {MAX_ATTEMPTS} attempts; the last held the "
        "integration lock, so a push from outside this repository moved it; "
        "nothing was published",
    )


def _retire_landed(
    repo: Path, lane: str, args: argparse.Namespace, *, tip: str
) -> None:
    """End the lane this landing published, as the queue runner does: the
    landing is a managed lane's terminal event on every route. The sweep
    then retires every other branch and lane the landing carried."""
    from tools import molt_dev_retire

    drv = _driver()

    def sweep(source: str | None) -> None:
        molt_dev_retire.retire_landed_branches(
            drv.Git(repo),
            f"{args.remote}/{args.branch}",
            tuple(drv.DEFAULT_IGNORE_GLOBS),
            source=source,
            keep=(f"refs/heads/{args.branch}",),
        )

    if not lane.startswith("lane/"):
        sweep(lane)
        return
    from tools.molt_dev_lanes import _main_checkout, _worktrees, retire_landed_lane

    main = _main_checkout(_worktrees(drv.Git(repo)))

    slug = lane.removeprefix("lane/")
    kept = retire_landed_lane(
        main,
        slug=slug,
        remote=args.remote,
        branch=args.branch,
        tip=tip,
        worktree=repo,
    )
    repo = main
    sweep(None)
    if kept is None:
        _ok(f"retired {lane}")
        return
    _install_hooks(repo)
    _warn(
        f"{lane} landed but was kept: {kept}. Integration owner: reconcile "
        f"custody, then run `molt_dev.py lane retire {slug}`; do not rerun "
        "landing gates."
    )


def _start_postsubmit(git: Git, args: argparse.Namespace) -> None:
    """Start the postsubmit runner. A queued landing starts it; a fast landing
    did not, so postsubmit last ran on 2026-11-16 while main took hundreds of
    fast landings (HF-937). A runner already active takes main's new head."""
    from tools import molt_dev_queue as queue

    main = git.worktree_paths()[0]
    try:
        queue._start_postsubmit(queue.queue_paths(main), main, args)
    except DriverError as exc:
        _warn(f"postsubmit was not started: {exc}")


def _install_hooks(repo: Path) -> None:
    """The lane now equals main, so its hooks are main's: install them, which
    turns on the pre-push receipt check for every worktree (section 9.4.4)."""
    from molt import checkout_provisioning
    from tools.molt_dev_lanes import lane_environment

    drv = _driver()
    try:
        for item in checkout_provisioning.ensure_all(
            repo,
            lane_environment(os.environ),
            ("git-hooks",),
            guard_source_root=drv._COMMANDS.repo_root,
        ):
            if item.provisioned:
                _ok(f"{item.name}: installed from the landed main")
    except checkout_provisioning.ProvisioningError as exc:
        _warn(f"the managed hooks were not installed: {exc}")


def _dry_run(git, repo: Path, *, head: str, base: str) -> int:
    """What a landing would do, from the lane as it is: no merge, no gate.

    Selection diffs the lane against its merge base with main, which is the
    lane's own change once main is merged in."""
    from tools.git_identity import merge_base
    from tools.landing_verdicts import needs_comparison
    from tools.molt_dev_gates import display
    from tools.molt_dev_policy import left_to_postsubmit, select_landing_gates

    merge = (
        "none"
        if git.is_ancestor(base, head)
        else f"merge {git.short(base)} into the lane"
    )
    _say(f"    merge: {merge}")
    fork = merge_base(head, base, run_git=lambda args: git._run(args).stdout)
    comparison = needs_comparison(git, base)
    _policy, config, touched, gates, matched = select_landing_gates(
        git, repo, head, fork, extra=[], comparison=comparison, fail_fast=not comparison
    )
    _say(
        f"    {len(touched)} touched path(s); matched rules: "
        f"{', '.join(r.name for r in matched) or 'none'}"
    )
    graph = config.graph_selection(touched)
    if graph is not None:
        _say(
            f"    dependency graph: {len(graph.selected)} test file(s) read a touched "
            f"path; {len(graph.run)} run in the try run"
        )
        for test, cells in sorted(graph.deferred.items()):
            _say(
                f"    deferred  {test}  ({', '.join(cells) or 'no proof cell owns it'})"
            )
        for test in left_to_postsubmit(graph, gates):
            _say(f"    postsubmit  {test}  (data reader; presubmit runs importers)")
    for gate in gates:
        role = (
            "static"
            if gate.static
            else "try-run"
            if gate.try_run
            else "deferred to postsubmit"
        )
        _say(f"    {role:8} {display(gate.command)}")
    _ok("dry run: nothing merged, tested or published")
    return EXIT_OK

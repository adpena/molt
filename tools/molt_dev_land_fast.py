"""`molt_dev.py land --fast`: the integrator's one push to main (HF-701).

The "not rocket science rule" (bors, homu, Zuul, merge queues): main advances
only to the exact tree that passed its gates. This command merges main into a
managed lane, tests that merged tree on the landing's mechanical affected set
(the static gates and the precheck's try run: direct-reader pytest cohorts,
changed-crate Clippy and changed-crate lib tests in every declared cell),
writes a landing receipt, and pushes one landing commit, whose text the
receipt generates, with ``--force-with-lease=refs/heads/main:<base>``. A main
that moved is merged; the static gates and the try-run gates the move can
affect run again, and the receipt carries the rest from the earlier base.
See docs/design/landing_queue.md, section 9.
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import sys
import tempfile
import threading
import time
from contextlib import nullcontext
from datetime import UTC, datetime
from enum import StrEnum
from functools import partial
from pathlib import Path
from types import ModuleType
from dataclasses import dataclass, field
from typing import TYPE_CHECKING, assert_never
from collections.abc import Callable

from tools import landing_receipt
from tools.cross_run import HostOS
from tools.driver_errors import EXIT_FAIL, EXIT_OK, CandidateFailure, DriverError
from tools.molt_dev_common import (
    COMMAND_TIMEOUT_EXIT,
    _fail,
    _ok,
    _run_fast_captured_command,
    _say,
    _step,
    _warn,
)

if TYPE_CHECKING:
    from tools.molt_dev import Git
    from tools.molt_dev_policy import SelectedGate

# A move of main between test and publication costs one more full test; three
# attempts bound a run while another actor keeps publishing.
MAX_ATTEMPTS = 3
# The queue runner holds the integration lock for one batch; publication waits
# for it rather than racing it.
LOCK_WAIT_SECONDS = 3600.0
MAIN_REF = "refs/heads/main"


def _driver() -> ModuleType:
    from tools import molt_dev

    return molt_dev


class Publication(StrEnum):
    LANDED = "landed"
    MAIN_MOVED = "main moved"


class FastStage(StrEnum):
    """Where a fast landing was when it stopped."""

    VALIDATE = "validate"
    PROBE = "probe"
    MERGE = "merge"
    REPAIR = "repair"
    PRECHECK = "precheck"
    CATCH_UP = "catch_up"
    PUBLISH = "publish"


class StopReason(StrEnum):
    """Why a fast landing stopped: the candidate, a refusal, or a run that
    could not finish."""

    CANDIDATE = "candidate"  # a check the change's own commits decide
    REFUSED = "refused"  # any other DriverError: a guard, Git, the host
    INCOMPLETE = "incomplete"  # the try run did not run every gate
    RED_MAIN = "red_main"  # main's post-submit failures did not all run
    MAIN_MOVED = "main_moved"  # main moved during every attempt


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


def cmd_land_fast(args: argparse.Namespace) -> int:
    """Land, and record a landing's stop in the queue's results: one row with
    its time, stage and reason class. A report or a test run records nothing."""
    progress = _Progress()
    landing = not (args.no_push or args.dry_run or args.keep_going)
    try:
        code = _land_fast(args, progress)
    except DriverError as exc:
        if landing:
            reason = (
                StopReason.CANDIDATE
                if isinstance(exc, CandidateFailure)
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


def _merge_main(git, repo: Path, base: str) -> str:
    """Merge ``base`` into the lane unless it is already an ancestor; a
    conflict that only generated outputs own is regenerated, any other aborts."""
    drv = _driver()
    head = drv.require_git_object_id(git.head_sha(), label="lane head")
    if git.is_ancestor(base, head):
        _ok(f"lane already contains {git.short(base)}; no merge")
        return head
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


def _receipt_for(
    precheck,
    *,
    base: str,
    tree: str,
    head: str,
    controller: str | None,
    started_at: str,
) -> dict:
    from tools.molt_dev_gates import display

    seconds = dict(precheck.seconds)
    gates = [
        landing_receipt.gate_record(
            phase=run.phase,
            command=display(gate.command),
            seconds=seconds.get(display(gate.command)),
            log=run.log(gate),
        )
        for run in precheck.runs
        for gate in run.gates
    ]
    gates.extend(precheck.carried)
    # The crate-test gate's typed summary line, never its human text.
    from tools.check_changed_crate_tests import SCHEMA as CRATE_TESTS_SCHEMA

    unverified: list[str] = []
    narrowed: list[str] = []
    for gate in gates:
        log = gate["log"]
        if not log or not Path(str(log)).is_file():
            continue
        for line in (
            Path(str(log)).read_text(encoding="utf-8", errors="replace").splitlines()
        ):
            if not line.startswith("{"):
                continue
            try:
                summary = json.loads(line)
            except json.JSONDecodeError:
                continue
            if (
                not isinstance(summary, dict)
                or summary.get("schema") != CRATE_TESTS_SCHEMA
            ):
                continue
            unverified.extend(summary.get("unverified", ()))
            unverified.extend(
                f"deferred to postsubmit: {item}"
                for item in summary.get("deferred", ())
            )
            narrowed.extend(
                "[" + "+".join(cell["sources"]) + "] " + ", ".join(cell["narrowed"])
                for cell in summary.get("cells", ())
                if cell.get("narrowed")
            )
    return landing_receipt.build_receipt(
        mode="fast",
        base=base,
        tree=tree,
        tested_commit=head,
        controller=controller,
        started_at=started_at,
        gates=gates,
        waived=[display(gate.command) for gate in precheck.waived],
        unverified=unverified,
        narrowed=narrowed,
        postsubmit_only=precheck.postsubmit_only,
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
    main's move cannot change its verdict; every other gate runs.
    """
    from tools.molt_dev_gates import display

    passed = {
        _gate_identity(str(record["command"])): record
        for record in prior["gates"]
        if record["phase"] != "static"
    }
    run: list[SelectedGate] = []
    carried: list[dict] = []
    for gate in gates:
        record = passed.get(_gate_identity(display(gate.command)))
        if record is None or gate.static or rerun(gate):
            run.append(gate)
        else:
            carried.append({"carried_from_base": prior["base"], **record})
    return run, carried


def _publish(
    git,
    repo: Path,
    *,
    remote: str,
    branch: str,
    base: str,
    head: str,
    tree: str,
    receipt: dict,
    subject: str,
    common_dir: Path,
) -> Publication:
    """Commit the landing commit and push it with the lease, under the
    repository integration lock. Returns LANDED or MAIN_MOVED; raises when the
    outcome cannot be established (nothing is reset then)."""
    drv = _driver()
    lock_path = drv._integration_lock_path(repo)
    _step("publish under the repository integration lock")
    handle = drv._try_acquire_file_lock(lock_path)
    if handle is None:
        _say("    waiting for the repository integration lock (a queue landing)")
        handle = drv._acquire_file_lock(
            lock_path,
            timeout_s=LOCK_WAIT_SECONDS,
            timeout_message="the integration lock stayed held; nothing was published",
            poll_s=2.0,
        )
    try:
        git.fetch(remote, branch)
        current = git.rev_parse(f"{remote}/{branch}")
        if current != base:
            _warn(f"{remote}/{branch} moved {git.short(base)} -> {git.short(current)}")
            return Publication.MAIN_MOVED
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
            landing_receipt.add_commit(common_dir, tree=tree, base=base, commit=landing)
        _step(
            f"push {git.short(landing)} to {remote}/{branch} with the lease on {git.short(base)}"
        )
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
        if observed == landing:
            git.fetch(remote, branch)
            if not git.is_ancestor(landing, git.rev_parse(f"{remote}/{branch}")):
                raise DriverError(
                    f"{remote} reports {MAIN_REF} = {landing}, but the fetched "
                    f"{remote}/{branch} does not contain it; investigate before landing again"
                )
            _ok(f"confirmed: {remote}/{branch} is {git.short(landing)}")
            return Publication.LANDED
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
        return Publication.MAIN_MOVED
    finally:
        drv._release_file_lock(handle)


def _land_fast(args: argparse.Namespace, progress: _Progress) -> int:
    drv = _driver()
    from tools.molt_dev_controller import integration_controller
    from tools.molt_dev_lanes import validate_lane_handoff
    from tools.molt_dev_policy import FAST_LANDING_BUDGET
    from tools.molt_dev_precheck import (
        PrecheckResult,
        keep_going_report,
        merge_precheck,
        precheck_landing,
        repair_landing,
    )
    from tools.molt_dev_change_ids import resolve_change_references
    from tools.molt_dev_gates import CancelReason, GateCancellation

    repo = Path(args.repo).resolve()
    git = drv.Git(repo)
    started = time.monotonic()
    head = drv.require_git_object_id(git.head_sha(), label="landing source")
    drv._assert_integration_source(git, head)
    lane = git.symbolic_head()
    if lane is None:
        raise DriverError("land --fast merges into a branch; this checkout is detached")
    subject = (args.subject or "").strip()
    if args.keep_going and not args.no_push:
        raise DriverError("--keep-going reports and never lands: add --no-push")
    if not (args.no_push or args.dry_run) and not subject:
        raise DriverError(
            "land --fast needs --subject: the landing commit's first line"
        )
    common_dir = drv._git_common_directory(repo)
    if common_dir is None:
        raise DriverError("cannot resolve the Git common directory")
    controller = integration_controller(args)
    if lane.startswith("lane/"):
        # A merged dependency refresh leaves the lane's inputs stale (as `land`).
        for item in validate_lane_handoff(git, lane, repo, head, provision=True):
            if item.provisioned:
                _ok(f"{item.name}: provisioned ({item.seconds:.2f} s)")
    from tools.molt_dev_policy import red_failure_gates, red_failures_left
    from tools.molt_dev_queue import (
        follow_main,
        main_health_report,
        main_red_failures,
        queue_paths,
    )

    health = main_health_report(queue_paths(repo))
    if health is not None:
        _warn(health)
    session_id = os.environ.get("MOLT_SESSION_ID", "devtool")
    if not args.dry_run:
        # The host that executes the try run decides. Gates that stay here
        # under a farm host (this host's cells, farm deferrals) probe before
        # they start (molt_dev_precheck); static gates launch no new executable.
        from tools.trunk_landing import gate_host, host_os

        farm_host = None if args.keep_going else gate_host(repo)
        progress.stage = FastStage.PROBE
        refuse_first_launch_stall(
            host_first_launch_check(farm_host and host_os(repo, farm_host)),
            Path(sys.executable).resolve(),
        )
    # The last complete receipt of this run: a later attempt reruns only the
    # try-run gates main's move since its base can affect.
    prior: dict | None = None
    for attempt in range(1, MAX_ATTEMPTS + 1):
        _step(f"land --fast attempt {attempt} of {MAX_ATTEMPTS} [{controller}]")
        progress.stage = FastStage.MERGE
        git.fetch(args.remote, args.branch)
        base = drv.require_git_object_id(
            git.rev_parse(f"{args.remote}/{args.branch}"), label="landing base"
        )
        if args.dry_run:
            return _dry_run(git, repo, head=git.head_sha(), base=base)
        head = _merge_main(git, repo, base)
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
        receipt = landing_receipt.read_receipt(common_dir, tree=tree, base=base)
        if receipt is not None and head in receipt["commits"] and not args.keep_going:
            _ok(
                f"receipt for tree {tree[:12]} on base {base[:12]} lists {git.short(head)}; not testing it again"
            )
        else:
            started_at = datetime.now(UTC).isoformat(timespec="seconds")
            carry_prior = None
            if prior is not None:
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
                keep_going: bool = False,
                stop_the_line: bool = False,
                run_only: tuple[SelectedGate, ...] | None = None,
            ) -> PrecheckResult | None:
                """The precheck of ``head``, stopped at once when main moves
                (the push would refuse it): None, and the next attempt tests
                the new merge."""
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
                            upstream_advanced=advanced.is_set,
                            carry_prior=carry_prior,
                            keep_going=keep_going,
                            stop_the_line=stop_the_line,
                            run_only=run_only,
                        )
                except GateCancellation as exc:
                    if (
                        exc.reason is not CancelReason.UPSTREAM_ADVANCED
                        or exc.unresolved
                    ):
                        raise
                    moved = git.remote_head(args.remote, args.branch) or "unknown"
                    _warn(
                        f"{args.remote}/{args.branch} moved {git.short(base)} -> "
                        f"{moved[:12]} during the gates; they stopped, and the next "
                        "attempt tests the new merge"
                    )
                    return None

            progress.stage = FastStage.PRECHECK
            precheck = gates_on_base(
                carry_prior=carry_proven,
                keep_going=args.keep_going,
                stop_the_line=not args.keep_going,
            )
            if precheck is None:
                head = git.head_sha()
                continue
            if args.keep_going:
                # A report, never a landing: no receipt, no push.
                table, failed = keep_going_report(precheck)
                _say(table)
                if not precheck.complete:
                    _warn(precheck.report())
                return EXIT_FAIL if failed or not precheck.complete else EXIT_OK
            if not precheck.complete:
                return progress.stop(
                    StopReason.INCOMPLETE,
                    f"land --fast pushes only a complete run; {git.short(head)} is not landed",
                )
            # Stop the line: on a red main only a landing that runs and passes
            # every red test and failed gate (a fix, a revert, or work on a
            # since-repaired main) is pushed. The try run selected every red
            # failure known when it started (molt_dev_policy.select_landing_gates);
            # a verdict that turned red during the gates adds failures, and only
            # those run now, on the same tree.
            red = main_red_failures(queue_paths(repo))
            if missing := red_failures_left(git, head, red, precheck.passed):
                late = red_failure_gates(missing)
                progress.stage = FastStage.CATCH_UP
                _step(
                    f"main's post-submit turned red during the gates; running its "
                    f"{len(missing)} new failure(s) on {git.short(head)}"
                )
                caught_up = gates_on_base(run_only=tuple(late))
                if caught_up is None:
                    head = git.head_sha()
                    continue
                precheck = merge_precheck(precheck, caught_up)
                missing = red_failures_left(git, head, red, precheck.passed)
                if not precheck.complete:
                    return progress.stop(
                        StopReason.INCOMPLETE,
                        f"land --fast pushes only a complete run; {git.short(head)} is not landed",
                    )
            if missing:
                shown = ", ".join(failure.name for failure in missing[:3])
                more = f" and {len(missing) - 3} more" if len(missing) > 3 else ""
                return progress.stop(
                    StopReason.RED_MAIN,
                    f"main's post-submit is red and this landing did not run "
                    f"{len(missing)} of its failure(s): {shown}{more}. Land a fix "
                    "or a revert that runs them, then land this.",
                )
            if red:
                _ok(f"main was red; this landing passed all {len(red)} failure(s)")
            drv._assert_integration_source(git, head)
            receipt = _receipt_for(
                precheck,
                base=base,
                tree=tree,
                head=head,
                controller=controller,
                started_at=started_at,
            )
            path = landing_receipt.write_receipt(common_dir, receipt)
            _ok(f"receipt {path}")
        prior = receipt
        if args.no_push:
            _ok(
                f"tested {git.short(head)} on {git.short(base)} in "
                f"{time.monotonic() - started:.0f} s; --no-push: nothing published"
            )
            return EXIT_OK
        progress.stage = FastStage.PUBLISH
        outcome = _publish(
            git,
            repo,
            remote=args.remote,
            branch=args.branch,
            base=base,
            head=head,
            tree=tree,
            receipt=receipt,
            subject=subject,
            common_dir=common_dir,
        )
        if outcome is Publication.LANDED:
            _ok(f"landed in {time.monotonic() - started:.0f} s")
            follow_main(git, remote=args.remote, branch=args.branch)
            _start_postsubmit(git, args)
            _retire_landed(git, repo, lane, args)
            return EXIT_OK
        head = git.head_sha()
    return progress.stop(
        StopReason.MAIN_MOVED,
        f"main moved during each of {MAX_ATTEMPTS} attempts; nothing was published",
    )


def _retire_landed(git: Git, repo: Path, lane: str, args: argparse.Namespace) -> None:
    """End the lane this landing published, as the queue runner does: the
    landing is a managed lane's terminal event on every route."""
    if not lane.startswith("lane/"):
        _say(
            f"    {lane} is not a managed lane, so its checkout is retained; "
            "land from a `lane start` lane to retire it automatically"
        )
        return
    from tools.molt_dev_lanes import retire_landed_lane

    slug = lane.removeprefix("lane/")
    kept = retire_landed_lane(
        repo,
        slug=slug,
        remote=args.remote,
        branch=args.branch,
        tip=git.head_sha(),
        worktree=repo,
    )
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
    from tools.molt_dev_gates import display
    from tools.molt_dev_policy import left_to_postsubmit, select_landing_gates

    merge = (
        "none"
        if git.is_ancestor(base, head)
        else f"merge {git.short(base)} into the lane"
    )
    _say(f"    merge: {merge}")
    fork = merge_base(head, base, run_git=lambda args: git._run(args).stdout)
    _policy, config, touched, gates, matched = select_landing_gates(
        git, repo, head, fork, extra=[]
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
        role = "static" if gate.static else "try-run" if gate.try_run else "waived"
        _say(f"    {role:8} {display(gate.command)}")
    _ok("dry run: nothing merged, tested or published")
    return EXIT_OK

#!/usr/bin/env python3
"""The landing queue: one runner owns main; agents enqueue and continue.

bors-ng tests a batch of approved changes merged onto main and bisects a
failed batch; Zuul and the GitHub merge queue test each change on top of the
changes ahead of it. ``molt_dev.py land`` writes one request and returns. The
runner, main's pinned driver or an explicitly adopted committed controller,
replays every ready lane onto main's tip
in its own sandbox worktree, runs the union of the batch's selected gates
once through ``integrate`` and publishes the tested commit. A failed batch
splits into halves until the failing lane stands alone; a lane that does not
apply leaves the batch. The runner lands one batch per process and then hands
off to main's newest controller, so every batch runs under the driver of the
main it lands on. See docs/design/landing_queue.md, "A queue with speculative
batches and bisection".
"""

from __future__ import annotations

import argparse
import json
import os
import shlex
import shutil
import tempfile
import time
from collections.abc import Callable, Iterator, Mapping, Sequence
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
from threading import Event
from types import ModuleType
from typing import TYPE_CHECKING, Any, Literal, NamedTuple, assert_never
from dataclasses import asdict, dataclass, replace
from datetime import UTC, datetime, timedelta
from enum import StrEnum
from heapq import nlargest
from pathlib import Path

from tools.check_ref_namespaces import LINUX_VM_NAMESPACE
from tools.controller_source import (
    controller_for_source,
    controller_source,
    controller_source_use,
)  # noqa: E402
from tools.molt_dev_controller import (
    ENVIRONMENT_NAME,
    add_pinned_controller_arguments,
    integration_controller,
    run_from_pinned_controller,
)  # noqa: E402
from tools.detached_execution import launch_detached, python_command
from tools.venv_exec import venv_python
from tools import finding_status, git_identity
from tools.molt_dev_policy import (
    FAST_LANDING_BUDGET,
    FailureKind,
    GateConfig,
    GateEnvironment,
    LandingClass,
    LandingMode,
    MainFailure,
    NotRun,
    SelectedGate,
    landing_class,
    main_failures,
)
from molt.path_custody import host_path_is_within
from molt.pytest_junit import PytestFailure
from molt.dx import storage_path
from molt.exact_json import read_exact, write_exact
from molt import process_model
from molt.file_locks import FileLockTimeout, _FileLockHandle
from tools.driver_errors import (
    EXIT_FAIL,
    EXIT_OK,
    EXIT_USAGE,
    CandidateFailure,
    DriverError,
    GateFailure,
    GateStopped,
    PublicationRace,
    PublicationUnconfirmed,
    RebaseConflict,
)  # noqa: E402
from tools.molt_dev_common import _COMMANDS, _fail, _ok, _step, _warn  # noqa: E402

if TYPE_CHECKING:
    from tools.landing_verdicts import FailureId
    from tools.cross_run import ExecutionIdentity

    # Imported for types only: tools.molt_dev imports this module.
    from tools.molt_dev import Git
    from tools.harness_memory_guard import GuardedCompletedProcess
    from tools.memory_guard_core.active_custody import ArtifactGuard


def _driver() -> ModuleType:
    """The canonical driver; imported late because it imports this module."""
    from tools import molt_dev

    return molt_dev


REQUEST_SCHEMA = "molt.landing-request.v2"
RESULT_SCHEMA = "molt.landing-result.v2"
PLAN_SCHEMA = "molt.landing-plan.v1"
TESTED_SCHEMA = "molt.landing-tested.v1"
# Retention: finished runner logs beyond the newest RUNNER_LOGS_KEPT, and
# results older than RESULT_DAYS, retire when a runner starts.
RUNNER_LOGS_KEPT = 20
RESULT_DAYS = 30
LAST_GREEN_REF = "refs/molt/last-green"
# v2 names each failure as a typed `MainFailure` record (`failures`).
POSTSUBMIT_SCHEMA = "molt.postsubmit-result.v2"
# One slot: the landing that discharged the newest red verdict. Each repair
# replaces it; only the newest decisive verdict is ever read.
POSTSUBMIT_REPAIR_SCHEMA = "molt.postsubmit-repair.v1"
POSTSUBMIT_REPAIR = "postsubmit-repair.json"
# `land --wait` watches for the queue's result record. Each look costs two
# stats and a lock probe, so the wait starts short and doubles to one second:
# a landing that takes two seconds is seen within a second of landing, and a
# long one costs one look per second. A fixed ten-second look made every
# `land --wait` end up to ten seconds after its landing (measured 2026-10-21:
# a 1.8 s fixture landing returned after 24.7 s).
_AWAIT_POLL_MIN_S = 0.05
_AWAIT_POLL_MAX_S = 1.0


class LandingStatus(StrEnum):
    """How a landing request closed; each result records exactly one."""

    LANDED = "landed"
    LANDED_RETIREMENT_FAILED = "landed_retirement_failed"
    FAILED = "failed"
    CONFLICT = "conflict"
    # The integrator withdrew it before any batch tested it (`queue withdraw`).
    WITHDRAWN = "withdrawn"
    # A run stopped before publication. Its result carries the stage and
    # the reason class (``stop``).
    STOPPED = "stopped"


class PostsubmitStatus(StrEnum):
    """Main's health verdict (docs/design/landing_queue.md, HF-655).

    Only RED implicates main's commits: a ``CandidateFailure``, such as a
    gate's own failure or a failing test in this run's JUnit. A runner, guard
    or storage stop with no such evidence is INCONCLUSIVE.
    """

    GREEN = "green"
    RED = "red"
    CANCELLED = "cancelled"
    INCONCLUSIVE = "inconclusive"
    CUSTODY_BLOCKED = "custody_blocked"


class PostsubmitCustody(StrEnum):
    GUARD = "guard"
    FARM = "farm"


@dataclass(frozen=True)
class PostsubmitHold:
    kind: PostsubmitCustody
    path: Path
    reason: str
    action: str

    def record(self) -> dict[str, str]:
        return {**asdict(self), "path": str(self.path)}

    @classmethod
    def read(cls, paths: QueuePaths) -> PostsubmitHold | None:
        try:
            paths.postsubmit_hold.lstat()
        except FileNotFoundError:
            return None
        data = read_exact(
            paths.postsubmit_hold, max_bytes=64 * 1024, label="postsubmit hold"
        )
        if data is None:
            return None
        return cls(
            PostsubmitCustody(data["kind"]),
            Path(data["path"]),
            data["reason"],
            data["action"],
        )

    @classmethod
    def blocking(cls, paths: QueuePaths) -> PostsubmitHold | None:
        """Probe custody without consuming the writer's durable hold."""
        hold = cls.read(paths)
        return hold if hold is not None and not hold.resolved(paths) else None

    def resolved(self, paths: QueuePaths) -> bool:
        match self.kind:
            case PostsubmitCustody.GUARD:
                return _postsubmit_custody_blocker(paths.postsubmit_sandbox) is None
            case PostsubmitCustody.FARM:
                from tools import trunk_loop as farm

                try:
                    return (
                        farm.read_run(self.path)["state"] in farm.CLOSED_WORKER_STATES
                        and farm.lease_state(self.path) is farm.LeaseState.RELEASED
                    )
                except (OSError, ValueError):
                    # Missing or unreadable observations cannot prove closure.
                    return False
        assert_never(self.kind)


# Only a green verdict advances the baseline. Health readers also keep red.
DECISIVE_POSTSUBMIT = frozenset({PostsubmitStatus.GREEN, PostsubmitStatus.RED})


def last_green(git) -> str | None:
    result = git._run(["rev-parse", "--verify", "--quiet", LAST_GREEN_REF], check=False)
    if result.returncode == 1:
        return None
    if result.returncode != 0:
        raise DriverError(f"cannot read {LAST_GREEN_REF}: {result.stderr}")
    return _driver().require_git_object_id(result.stdout.strip(), label="last green")


def _advance_last_green(
    git: Git, upstream_ref: str, commit: str, green: str
) -> str | None:
    """Move last green to a green ``commit`` still in main's history.

    Last green is the newest commit of main's history with a green verdict. A
    verdict slower than the landing rate still qualifies its commit, so the
    ref follows any tested commit that main contains. The compare-and-swap
    on ``green`` (an ancestor of ``commit``) keeps it from moving backward,
    and ``verify`` binds the observed main. Returns the refusal, or None.
    """
    main = git.rev_parse(upstream_ref)
    if not git.is_ancestor(commit, main):
        return f"{commit} is outside {upstream_ref} {main}"
    advanced = git._run(
        ["update-ref", "--stdin", "-z"],
        input_text=(
            f"verify {upstream_ref}\0{main}\0"
            f"update {LAST_GREEN_REF}\0{commit}\0{green}\0"
        ),
        check=False,
    )
    if advanced.returncode:
        return advanced.stderr.strip() or "update-ref failed"
    return None


def _apply_retained_green(
    git: Git,
    retained: Sequence[Mapping[str, Any]],
    upstream_ref: str,
    green: str | None,
) -> str | None:
    """Apply the newest green verdict past the ref that main still contains.

    A newer red verdict on a later commit does not hide it: last green names
    the newest green commit of main's history, not the latest verdict.
    """
    if green is None:
        return green
    commit = None
    try:
        main = git.rev_parse(upstream_ref)
        commit = next(
            (
                record["commit"]
                for record in retained
                if record["status"] == PostsubmitStatus.GREEN
                and record["commit"] != green
                and git.is_ancestor(green, record["commit"])
                and git.is_ancestor(record["commit"], main)
            ),
            None,
        )
        if commit is None:
            return green
        refused = _advance_last_green(git, upstream_ref, commit, green)
    except DriverError as exc:
        refused = str(exc)
    if refused:
        _warn(f"retained green verdict for {commit} not applied; {refused}")
        return green
    _ok(f"{LAST_GREEN_REF} advanced to {commit} from its retained verdict")
    return commit


def postsubmit_results(
    paths: QueuePaths,
    *,
    limit: int | None = None,
    statuses: frozenset[PostsubmitStatus] | None = None,
) -> list[dict[str, Any]]:
    """Completed health receipts, kept in the existing integration evidence store."""
    if limit is not None and limit < 0:
        raise DriverError("--recent must be non-negative", code=EXIT_USAGE)
    if limit == 0:
        return []

    def records():
        for path in paths.evidence.glob("*.postsubmit-result.json"):
            record = json.loads(path.read_text(encoding="utf-8"))
            if record.get("schema") != POSTSUBMIT_SCHEMA:
                continue
            status = PostsubmitStatus(record["status"])
            if statuses is None or status in statuses:
                yield record

    def key(record):
        # Receipts predating writer-assigned order precede all numbered ones.
        return (
            record.get("publication_sequence", 0),
            datetime.fromisoformat(record["finished_at"]),
            record["commit"],
        )

    return (
        sorted(records(), key=key, reverse=True)
        if limit is None
        else nlargest(limit, records(), key=key)
    )


def _last_decisive_red(paths: QueuePaths) -> dict[str, Any] | None:
    """The newest decisive verdict if it is red and no landing repaired it.

    A verdict is a fact about its commit. A landing that passed every live
    obligation, then reached main, discharges it
    (``record_red_repair``); the repair's own post-submit decides what is
    next. On 2026-12-13 a stale red verdict held every landing for up to
    90 minutes after its repair was on main.
    """
    newest = postsubmit_results(
        paths,
        limit=1,
        statuses=DECISIVE_POSTSUBMIT,
    )
    if not newest or PostsubmitStatus(newest[0]["status"]) is not PostsubmitStatus.RED:
        return None
    repair = paths.evidence / POSTSUBMIT_REPAIR
    if repair.is_file():
        record = read_exact(repair, max_bytes=4096, label="postsubmit repair")
        if (
            record.get("schema") == POSTSUBMIT_REPAIR_SCHEMA
            and record.get("commit") == newest[0]["commit"]
        ):
            return None
    return newest[0]


class RedVerdict(NamedTuple):
    """The red main verdict a landing tested against."""

    commit: str
    failures: tuple[MainFailure, ...]
    observations: tuple[FailureId, ...] = ()


def main_red_verdict(paths: QueuePaths) -> RedVerdict | None:
    record = _last_decisive_red(paths)
    if record is None:
        return None
    from tools.landing_verdicts import base_observations

    commit = str(record["commit"])
    failures = record_failures(record)
    output = record.get("gate_output")
    observations = (
        base_observations(Path(output), commit, failures)
        if isinstance(output, str)
        and output
        and record.get("failures_complete") is True
        and not record.get("deferred")
        else ()
    )
    return RedVerdict(commit, failures, observations)


def record_red_repair(
    paths: QueuePaths, verdict: RedVerdict | None, *, repair: str
) -> None:
    """Record where all live obligations were verified on main.

    Absent tests may already have disappeared before this landing.
    A verdict that names no failure proves nothing, so it
    stays owed. Failures an incomplete verdict never found are no verdict;
    the repair's own post-submit finds them."""
    if verdict is None or not verdict.failures:
        return
    write_exact(
        paths.evidence / POSTSUBMIT_REPAIR,
        {
            "schema": POSTSUBMIT_REPAIR_SCHEMA,
            "commit": verdict.commit,
            "repair": repair,
            "failures": len(verdict.failures),
        },
    )
    _ok(f"red verdict at {verdict.commit[:10]} discharged at {repair[:10]}")


def record_failures(record: Mapping[str, Any]) -> tuple[MainFailure, ...]:
    """A postsubmit receipt's failures."""
    return tuple(MainFailure.load(failure) for failure in record["failures"])


def main_red_failures(paths: QueuePaths) -> tuple[MainFailure, ...]:
    """The failures of the latest decisive main verdict if it was red."""
    record = _last_decisive_red(paths)
    if record is None:
        return ()
    if record.get("failures_complete") is False:
        _warn(f"main's red verdict at {str(record['commit'])[:10]} is {_INCOMPLETE}")
    return record_failures(record)


def main_red_tests(paths: QueuePaths, *, repo: Path) -> frozenset[str] | None:
    """The tests the latest decisive main verdict names red.

    None when a test it does not name may still be red on main: the verdict
    stopped before it found every failure, it deferred a gate, or it names a
    gate that runs pytest and failed without naming its tests. With no red
    verdict the set is empty: nothing is known red, which is not a proof
    that main is green.
    """
    from tools.molt_dev_gates import gate_runs_pytest

    record = _last_decisive_red(paths)
    if record is None:
        return frozenset()
    failures = record_failures(record)
    if (
        record.get("failures_complete") is False
        or record.get("deferred")
        or any(
            failure.kind is FailureKind.GATE
            and failure.gate is not None
            and gate_runs_pytest(failure.gate, repo=repo)
            for failure in failures
        )
    ):
        return None
    return frozenset(
        failure.name for failure in failures if failure.kind is FailureKind.TEST
    )


_INCOMPLETE = (
    "incomplete: a gate did not finish or did not run, so other failures are unknown"
)


def main_unproven_report(paths: QueuePaths) -> str | None:
    """The gates that main's newest verdict could not run, or None. This is
    not a red main: no failure is known, and no pass either."""
    decided = DECISIVE_POSTSUBMIT | {PostsubmitStatus.INCONCLUSIVE}
    newest = postsubmit_results(paths, limit=1, statuses=decided)
    unfit = newest[0].get("not_run") if newest else None
    if not unfit:
        return None
    return (
        f"main's post-submit at {str(newest[0]['commit'])[:10]} left "
        f"{len(unfit)} gate(s) without a verdict: "
        + "; ".join(NotRun.from_record(item).diagnostic() for item in unfit)
    )


def main_health_report(paths: QueuePaths) -> str | None:
    """A warning when the latest decisive main verdict is red.

    ``land --fast`` runs part of its selected gates and leaves the rest to
    post-submit; on 2026-11-30 post-submit stayed red about 12 hours (40
    failing tests) because nothing showed it to the person landing.
    """
    record = _last_decisive_red(paths)
    if record is None:
        return None
    # A failed gate stands before the failed tests: a fast landing leaves
    # some gates to postsubmit, so this line is where their failure is seen.
    failures = sorted(
        record_failures(record), key=lambda failure: failure.kind is FailureKind.TEST
    )
    failing = [failure.name for failure in failures]
    shown = ", ".join(failing[:3]) + (
        f" and {len(failing) - 3} more" if len(failing) > 3 else ""
    )
    if record.get("failures_complete") is False:
        shown += f" ({_INCOMPLETE})"
    return (
        f"main's post-submit is RED at {str(record['commit'])[:10]} "
        f"(finished {record['finished_at']}): {len(failing)} failure(s): "
        f"{shown or 'see its receipt'}. Repair or revert before landing more."
    )


def follow_main(git: Git, target: str, *, remote: str, branch: str) -> None:
    """Move the primary checkout to ``target``, the main that just advanced.

    Sessions start in the primary checkout (the Git common directory's main
    worktree) and run its hooks and queue tools; nothing else moves it. It
    fell 2,446 commits behind (2026-11-07) and 651 behind (2026-12-07).
    Only a clean checkout on a detached HEAD or on ``branch``, with no
    commit that ``target`` lacks, moves, and only by fast-forward;
    a dirty, ahead or switched checkout is left untouched, with one line.
    Landings that follow each other here take the checkout's lease in any
    order; the older main leaves the newer one in place.
    """
    with _driver().primary_checkout_lease(git.repo):
        _follow_main(git, target, remote=remote, branch=branch)


def _follow_main(git: Git, target: str, *, remote: str, branch: str) -> None:
    primary = git.worktree_paths()[0]
    mirror = type(git)(primary)
    current = mirror._run(
        ["symbolic-ref", "--quiet", "--short", "HEAD"], check=False
    ).stdout.strip()
    head = mirror.head_sha()
    if current not in ("", branch):
        reason = f"is on {current}, not {branch}"
    elif mirror._run(["status", "--porcelain", "--untracked-files=no"]).stdout.strip():
        reason = "has uncommitted changes"
    elif head == target:
        return
    elif mirror.is_ancestor(target, head) and mirror.is_ancestor(
        head, f"refs/remotes/{remote}/{branch}"
    ):
        return  # A newer landing already moved it.
    elif not mirror.is_ancestor(head, target):
        reason = f"has commits {remote}/{branch} lacks"
    else:
        moved = mirror._run(
            ["merge", "--ff-only", "--quiet", target]
            if current
            else ["checkout", "--quiet", "--detach", target],
            check=False,
        )
        if moved.returncode == 0:
            _ok(
                f"primary checkout {primary} follows {remote}/{branch} at {target[:12]}"
            )
            return
        reason = f"did not fast-forward: {moved.stderr.strip()}"
    _warn(f"primary checkout {primary} {reason}; not moved")


def recent_postsubmit_failures(
    paths: QueuePaths, *, now: float | None = None
) -> tuple[str, ...]:
    cutoff = (time.time() if now is None else now) - 24 * 60 * 60
    failed: dict[str, None] = {}
    for record in postsubmit_results(paths):
        if datetime.fromisoformat(record["finished_at"]).timestamp() < cutoff:
            continue
        match PostsubmitStatus(record["status"]):
            case PostsubmitStatus.RED:
                # Test selection reads failing tests; a failed gate names none.
                failed.update(
                    (failure.name, None)
                    for failure in record_failures(record)
                    if failure.gate is None
                )
            case (
                PostsubmitStatus.GREEN
                | PostsubmitStatus.CANCELLED
                | PostsubmitStatus.INCONCLUSIVE
                | PostsubmitStatus.CUSTODY_BLOCKED
            ):
                pass
            case state:
                assert_never(state)
    return tuple(failed)


def _postsubmit_failures(output: Path) -> tuple[str, ...]:
    """Failing tests of this run's first attempts, minus the tests a retry
    passed alone (``molt_dev_gates.recorded_flaky_tests``)."""
    from molt.pytest_junit import PytestOutcome, junit_outcomes
    from tools.molt_dev_gates import gate_evidence_directories, recorded_flaky_tests

    directories = gate_evidence_directories(output)
    flaky = recorded_flaky_tests(output, directories=directories)
    failures: dict[str, None] = {}
    reports = (
        path
        for directory in directories
        for path in sorted(directory.glob("gate-*.junit.xml"))
    )
    for path in reports:
        try:
            outcomes = junit_outcomes(path)
        except ValueError as exc:
            raise DriverError(f"postsubmit JUnit: {exc}") from exc
        failures.update(
            (node, None)
            for node, outcome in outcomes.items()
            if outcome is PytestOutcome.FAILED and node not in flaky
        )
    return tuple(failures)


def _postsubmit_reverts(
    git, head: str, green: str | None
) -> tuple[list[str], list[str]]:
    suspects = git._run(
        ["rev-list", head, *(["^" + green] if green else [])]
    ).stdout.splitlines()
    if green is None:
        return suspects, []  # There is no proven restore target yet.
    first_parents = git._run(
        ["rev-list", "--first-parent", "--parents", f"{green}..{head}"]
    ).stdout.splitlines()
    commands = []
    for row in first_parents:
        commit, *parents = row.split()
        commands.append(
            "git revert --no-edit " + ("-m 1 " if len(parents) > 1 else "") + commit
        )
    return suspects, commands


# Culprit search reruns only the failures; more than this are a broken
# main, not one commit's regression, and get a human.
CULPRIT_MAX_TESTS = 20


def bisect_culprit(
    candidates: Sequence[str], fails: Callable[[str], bool]
) -> tuple[str, str] | None:
    """The first commit in ``candidates`` (oldest first, all after a green
    commit, the last known to fail) whose tests fail, and its predecessor.

    ``fails(commit)`` runs the failing tests at ``commit``. The search is
    `git bisect run` over first parents: green is the implicit lower bound and
    the last candidate the upper. Returns (culprit, parent) with the parent
    the green commit when the first candidate is the culprit.
    """
    if len(candidates) < 2:
        return None
    lo, hi = 0, len(candidates) - 1  # candidates[0] is the green commit
    while hi - lo > 1:
        mid = (lo + hi) // 2
        if fails(candidates[mid]):
            hi = mid
        else:
            lo = mid
    return candidates[hi], candidates[lo]


def _culprit_failures(
    output: Path, failures: Sequence[MainFailure]
) -> dict[MainFailure, PytestFailure | None]:
    """Each failure with the evidence its probe corroborates: a test's stable
    local call failure; a failed gate is reproduced by its exit status."""
    from molt.pytest_junit import PytestOutcome, junit_results
    from tools.molt_dev_gates import FARM_EVIDENCE_DIRECTORY, gate_evidence_directories

    requested = {failure.name for failure in failures if failure.gate is None}
    evidence: dict[str, PytestFailure] = {}
    for directory in gate_evidence_directories(output):
        for report in sorted(directory.glob("gate-*.junit.xml")):
            for node, result in junit_results(report).items():
                if node not in requested or result.outcome is not PytestOutcome.FAILED:
                    continue
                if directory.is_relative_to(output / FARM_EVIDENCE_DIRECTORY):
                    raise DriverError(
                        f"matched farm provider evidence is unavailable for {node}"
                    )
                failure = result.failure
                if failure is None or not (failure.message or failure.traceback):
                    raise DriverError(f"no original call failure evidence for {node}")
                if evidence.setdefault(node, failure) != failure:
                    raise DriverError(f"original call failure changed for {node}")
    if evidence.keys() != requested:
        raise DriverError("original call failure evidence is incomplete")
    return {
        failure: None if failure.gate is not None else evidence[failure.name]
        for failure in failures
    }


def _culprit_environment(repo: Path, evidence: Path) -> GateEnvironment:
    """Pin one local interpreter and disk provider before switching revisions."""
    from molt.cargo_execution_policy import cargo_output_paths
    from molt.disk_capacity import require_build_capacity
    from molt.dx import scratch_storage
    from molt.process_environment import ProcessEnvironment
    from molt.temporary_artifacts import scratch_roots

    driver = _driver()
    baseline = driver.gate_environment(
        repo, session_id="postsubmit-culprit", create_dirs=False
    )
    storage = scratch_storage(baseline)
    if storage.mode != "disk":
        raise DriverError("culprit probes require disk scratch")
    root = storage.root or evidence / "scratch"
    # An explicit selection of the default tmp root still lets the guard
    # select Hot. Place culprit scratch underneath it to pin the disk.
    if storage.root is not None and any(
        not path.is_relative_to(root) for path in scratch_roots(repo, baseline)
    ):
        root /= "culprit"
    # One admission for culprit scratch and the shared target its builds write.
    require_build_capacity(
        (root, *cargo_output_paths((), cwd=repo, env=baseline)), env=baseline
    )
    root.mkdir(parents=True, exist_ok=True)
    baseline.update(
        MOLT_SCRATCH_STORAGE=f"disk:{root}",
        TMPDIR=str(root),
        TMP=str(root),
        TEMP=str(root),
    )
    return driver.prepare_gate_environment(
        repo, ProcessEnvironment(baseline), requires_python=True
    )


def _fails_at(
    sandbox: Git,
    commit: str,
    failing: Mapping[MainFailure, PytestFailure | None],
    environment: GateEnvironment,
    evidence: Path,
) -> bool:
    """True when every failure reproduces at ``commit``, False when none
    does; a split verdict is not one commit's regression and stops the
    search."""
    tests = {
        failure.name: found
        for failure, found in failing.items()
        if failure.gate is None and found is not None
    }
    verdicts = []
    if tests:
        verdicts.append(_tests_fail_at(sandbox, commit, tests, environment, evidence))
    verdicts += [
        _gate_fails_at(sandbox, commit, index, failure.gate, environment, evidence)
        for index, failure in enumerate(failing)
        if failure.gate is not None
    ]
    if all(verdicts):
        return True
    if not any(verdicts):
        return False
    raise DriverError(f"failures split at {commit}: not one commit's regression")


def _gate_fails_at(
    sandbox: Git,
    commit: str,
    index: int,
    gate: SelectedGate,
    environment: GateEnvironment,
    evidence: Path,
) -> bool:
    """A failed gate's qualified verdict at ``commit``: its exit status."""
    from tools.molt_dev_gates import _local_command, gate_output_dir

    probe = gate_output_dir(evidence / commit[:12] / f"gate-{index}" / "receipt.json")
    argv = _local_command(0, gate, "", repo=sandbox.repo).argv
    result = _probe_at(
        sandbox, commit, argv, environment, probe, timeout=FAST_LANDING_BUDGET.seconds
    )
    return result.returncode != 0


def _tests_fail_at(
    sandbox: Git,
    commit: str,
    failures: Mapping[str, PytestFailure],
    environment: GateEnvironment,
    evidence: Path,
) -> bool:
    """Return a qualified pytest verdict, or stop bisection on uncertainty."""
    from pytest import ExitCode
    from molt.pytest_junit import PytestOutcome, junit_results
    from tools.molt_dev_gates import gate_output_dir

    probe = gate_output_dir(evidence / commit[:12] / "receipt.json")
    report = probe / "pytest.xml"
    result = _probe_at(
        sandbox,
        commit,
        (
            "python",
            "-m",
            "pytest",
            "-q",
            "-p",
            "no:randomly",
            "--run-flaky",
            "-o",
            "junit_family=xunit1",
            f"--junitxml={report}",
            *failures,
        ),
        environment,
        probe,
        timeout=600,
    )
    if result.returncode not in (ExitCode.OK, ExitCode.TESTS_FAILED):
        raise DriverError(f"unqualified culprit probe at {commit}: {probe}")
    outcomes = junit_results(report, require_call_outcomes=True)
    if outcomes.keys() == failures.keys():
        if result.returncode == ExitCode.OK and all(
            result.outcome is PytestOutcome.PASSED for result in outcomes.values()
        ):
            return False
        if result.returncode == ExitCode.TESTS_FAILED and all(
            result.failure == failures[node] for node, result in outcomes.items()
        ):
            return True
    raise DriverError(
        f"culprit probe did not corroborate the original tests at {commit}: {report}"
    )


def _probe_at(
    sandbox: Git,
    commit: str,
    argv: tuple[str, ...],
    environment: GateEnvironment,
    probe: Path,
    *,
    timeout: float,
) -> GuardedCompletedProcess[str]:
    """Run ``argv`` at ``commit`` in the pinned culprit environment and disk;
    return the guarded result, or stop bisection on an unqualified run (a
    timeout or cancellation included). The replay owns its timeout."""
    from molt.disk_capacity import require_build_capacity
    from molt.dx import RunContext, artifact_root, scratch_storage
    from molt.temporary_artifacts import scratch_roots
    from tools import harness_memory_guard
    from tools.molt_dev_gates import GateOutcome, GateVerdict, _classify_gate
    from tools.proof_plan import CargoTargetAccess

    sandbox._run(["switch", "--detach", "--quiet", commit])
    command, env = _driver()._gate_environment(argv, sandbox.repo, environment)
    assert not isinstance(command, str)
    scratch = scratch_storage(env).root
    if scratch is None or not all(
        path.is_relative_to(scratch) for path in scratch_roots(sandbox.repo, env)
    ):
        raise DriverError(f"culprit probe cannot bind fixed scratch at {commit}")
    outputs = (
        scratch,
        probe,
        artifact_root(sandbox.repo, env),
        Path(env["CARGO_TARGET_DIR"]),
    )
    require_build_capacity(outputs, env=env)
    RunContext(sandbox.repo).materialize_environment(
        env, protected_python_root=environment.python_root
    )
    guard = harness_memory_guard.HarnessExecutionContext.from_env(
        "MOLT_DEV_TEST", env, repo_root=sandbox.repo
    )
    result = guard.run(
        command,
        cwd=sandbox.repo,
        capture_tail_bytes=8192,
        stdout_capture_path=probe / "stdout.log",
        stderr_capture_path=probe / "stderr.log",
        timeout=timeout,
    )
    verdict = _classify_gate(
        GateOutcome(result),
        (),
        cancel_requested=False,
        cargo_target_access=CargoTargetAccess.SHARED,
    )
    _write_json(probe / "guard.json", verdict)
    require_build_capacity(outputs, env=env)
    scratch_receipt = (result.temporary_artifacts or {}).get("receipt")
    if (
        (
            scratch_receipt is not None
            and not Path(str(scratch_receipt)).is_relative_to(scratch)
        )
        or GateVerdict.decide(verdict) not in (GateVerdict.PASSED, GateVerdict.FAILED)
        or result.child_returncode != result.returncode
        or result.timed_out
    ):
        raise DriverError(f"unqualified culprit probe at {commit}: {probe}")
    return result


def find_and_revert_culprit(
    git: Git,
    sandbox: Git,
    green: str,
    head: str,
    failing: Mapping[MainFailure, PytestFailure | None],
    *,
    evidence: Path,
    remote: str,
    branch: str,
) -> dict[str, object]:
    """Find the commit that broke ``failing`` and revert it on main.

    Corroborate the head, culprit and parent using the same local admitted
    interpreter and disk. Require the original local call failures twice, a
    passing parent and a revert that applies on current main.
    """
    outcome: dict[str, object] = {"culprit": None, "reverted": None, "reason": None}
    if not failing or len(failing) > CULPRIT_MAX_TESTS:
        outcome["reason"] = f"{len(failing)} failure(s): not one commit's regression"
        return outcome
    chain = git._run(
        ["rev-list", "--first-parent", "--reverse", f"{green}..{head}"]
    ).stdout.split()
    if not chain:
        outcome["reason"] = "no commit between green and head"
        return outcome
    try:
        sandbox._run(["switch", "--detach", "--quiet", head])
        environment = _culprit_environment(sandbox.repo, evidence)

        def fails(commit: str) -> bool:
            return _fails_at(sandbox, commit, failing, environment, evidence)

        if not fails(head):
            outcome["reason"] = "head does not reproduce the reported failures"
            return outcome
        found = bisect_culprit([green, *chain], fails)
        assert found is not None
        culprit, parent = found
        outcome["culprit"] = culprit
        # The upper bound was already observed red during this search.
        if not (fails(culprit) and not fails(parent)):
            outcome["reason"] = "culprit not confirmed (fail twice, parent passes)"
            return outcome
    except (DriverError, OSError, ValueError) as exc:
        outcome["culprit"] = None
        outcome["reason"] = f"culprit probe inconclusive: {exc}"
        return outcome
    # Probes run without the writer lease. Recheck the exact red head after
    # acquiring it so a newer landing cannot be reverted on stale evidence.
    with _driver().integration_lease(git.repo, wait=True):
        git.fetch(remote, branch)
        upstream = git.rev_parse(f"{remote}/{branch}")
        if upstream != head:
            outcome["reason"] = f"main moved to {upstream}; await its own verdict"
            return outcome
        sandbox._run(["switch", "--detach", "--quiet", upstream])
        parents = sandbox._run(
            ["rev-list", "--parents", "-n", "1", culprit]
        ).stdout.split()
        revert = [
            "revert",
            "--no-commit",
            *(["-m", "1"] if len(parents) > 2 else []),
            culprit,
        ]
        try:
            sandbox._run(revert)
        except DriverError as exc:
            sandbox._run(["revert", "--abort"], check=False)
            outcome["reason"] = f"revert does not apply on main: {exc}"
            return outcome
        sandbox._run(
            [
                "commit",
                "--no-verify",
                "-m",
                f"Revert {culprit[:12]}: postsubmit culprit for {len(failing)} failure(s)\n\n"
                f"Automatic revert: {', '.join(failure.name for failure in failing)} "
                f"fail at {culprit} and pass at "
                f"its parent {parent} (twice confirmed). Reland with the fix.",
            ]
        )
        sandbox._run(
            [
                "push",
                "--no-verify",
                f"--force-with-lease={branch}:{upstream}",
                remote,
                f"HEAD:{branch}",
            ]
        )
        outcome["reverted"] = sandbox.head_sha()
        return outcome


def _run_postsubmit_gates(
    git: Git,
    head: str,
    green: str | None,
    output: Path,
) -> tuple[dict, ...]:
    """The ordinary selection, admission, executor and receipts, without publication."""
    from tools.molt_dev_policy import select_landing_gates
    from tools.molt_dev_gates import display

    from tools.cross_run import FarmPurpose
    from tools.trunk_landing import farm_platform

    drv = _driver()
    repo = git.repo
    host = farm_platform(repo, FarmPurpose.POSTSUBMIT)
    policy, config, _touched, gates, _rules = select_landing_gates(
        git,
        repo,
        head,
        green,
        extra=[],
        mode=LandingMode.POSTSUBMIT,
        execution=host,
    )
    drv._assert_integration_source(git, head)
    try:
        return _run_postsubmit_shares(
            git, head, gates, policy, config, output, host=host
        )
    except CandidateFailure as exc:
        # The RED record names each failed gate (molt_dev_policy.MainFailure).
        exc.failed_gates = tuple(
            gate.record() for gate in gates if display(gate.command) in exc.shown
        )
        raise


def _run_postsubmit_shares(
    git: Git,
    head: str,
    gates: list[SelectedGate],
    policy: str,
    config: GateConfig,
    output: Path,
    *,
    host: tuple[ExecutionIdentity, ...] | None,
) -> tuple[dict, ...]:
    """Run the selection here, or split it between this host and the farm.

    Both shares qualify this exact commit while newer tips coalesce in the tracking ref.
    Keep ownership of the sandbox until both guards have closed.
    """
    from tools.molt_dev_gates import (
        POSTSUBMIT_FALLBACK_EVIDENCE_DIRECTORY,
        GateCancellation,
        GatesNotRun,
    )
    from tools.trunk_landing import RemoteGateSuperseded

    repo = git.repo
    if not host:
        if any(gate.native_corpus for gate in gates):
            raise DriverError("the native differential corpus requires a farm host")
        return _run_postsubmit_local_share(git, head, gates, policy, config, output)
    foreign = config.foreign_cells(*host)
    # One host takes the share whole; the rest is the local share, whose
    # admission defers what this host cannot run either.
    placed, _left = config.whole_share(
        host, [gate for gate in gates if config.runs_on(gate, foreign)]
    )
    remote = list(placed)
    if not remote:
        return _run_postsubmit_local_share(git, head, gates, policy, config, output)

    local = [gate for gate in gates if gate not in remote]
    _step(
        f"postsubmit: {len(remote)} of {len(gates)} gate(s) run on the farm "
        f"({', '.join(map(str, host))})"
    )
    # The farm collector stays on the main thread so that its signal handlers
    # still close the admitted worker before the controller exits. A farm
    # share that raises stops the local one, so the executor does not wait.
    stop_local = Event()
    not_run: list[NotRun] = []
    with ThreadPoolExecutor(max_workers=1) as executor:
        local_result = (
            executor.submit(
                _run_postsubmit_local_share,
                git,
                head,
                local,
                policy,
                config,
                output,
                stop=stop_local,
            )
            if local
            else None
        )
        try:
            farm = _run_postsubmit_farm_share(
                repo,
                head,
                remote,
                config,
                output,
            )
            if farm.failure is not None:
                _warn(f"farm postsubmit gates failed: {farm.failure}")
            not_run.extend(farm.not_run)
            local_failure = None
            try:
                deferred = local_result.result() if local_result is not None else ()
            except CandidateFailure as exc:
                local_failure = exc
                deferred = ()
            except GatesNotRun as exc:
                not_run.extend(exc.not_run)
                deferred = ()
        except RemoteGateSuperseded:
            stop_local.set()
            if local_result is not None:
                try:
                    local_result.result()
                except GateCancellation as exc:
                    if exc.unresolved:
                        raise
                except GatesNotRun:
                    pass
                except CandidateFailure as exc:
                    if isinstance(exc, GateFailure) and not exc.clean_closure:
                        raise
            raise
        finally:
            stop_local.set()

    fallback = [gate for gate in remote if gate not in farm.routed]
    failed = (*(local_failure.shown if local_failure else ()), *farm.failed)
    try:
        if fallback and not (
            isinstance(local_failure, GateFailure) and not local_failure.clean_closure
        ):
            try:
                deferred += _run_postsubmit_local_share(
                    git,
                    head,
                    fallback,
                    policy,
                    config,
                    output / POSTSUBMIT_FALLBACK_EVIDENCE_DIRECTORY,
                )
            except GatesNotRun as exc:
                not_run.extend(exc.not_run)
        if local_failure is not None:
            raise local_failure
        if farm.failure is not None:
            raise CandidateFailure(f"farm postsubmit gates failed: {farm.failure}")
    except CandidateFailure as exc:
        # One failure names every gate that failed in any share.
        exc.shown = tuple(dict.fromkeys((*failed, *exc.shown)))
        exc.incomplete |= bool(not_run)
        raise
    if not_run:
        raise GatesNotRun(not_run)
    return deferred


def _run_postsubmit_local_share(
    git: Git,
    head: str,
    gates: list[SelectedGate],
    policy: str,
    config: GateConfig,
    output: Path,
    *,
    stop: Event | None = None,
) -> tuple[dict, ...]:
    from molt.dx import RunContext
    from tools.molt_dev_gates import (
        POSTSUBMIT_FALLBACK_EVIDENCE_DIRECTORY,
        CancelReason,
        admit_selected_output_capacity,
        gate_runs_pytest,
        passed_peaks,
        run_selected_gates,
    )

    drv = _driver()
    repo = git.repo
    prepared = config.prepare(
        gates,
        baseline=drv.gate_environment(repo, session_id="postsubmit", create_dirs=False),
        prepare_python=lambda baseline, needed: drv.prepare_gate_environment(
            repo, baseline, requires_python=needed
        ),
    )
    gates = prepared.runnable()
    outputs = config.cargo_outputs(prepared.environments, gates)
    requirements = admit_selected_output_capacity(outputs, prepared.environments)
    for environment in prepared.environments.values():
        RunContext(repo).materialize_environment(
            environment.environment, protected_python_root=environment.python_root
        )
    runtime = drv._gate_runtime(
        git,
        head,
        repo=repo,
        policy=policy,
        config=config,
        environments=prepared.environments,
        cargo_outputs=outputs,
        capacity_requirements=requirements,
        progress=drv._IntegrationProgress(),
        toolchains=prepared.fingerprints,
        receipt_kind="postsubmit",
        mode=LandingMode.POSTSUBMIT,
        cancelled=lambda: stop is not None and stop.is_set(),
        cancel_reason=CancelReason.FARM_SHARE_STOPPED,
        deferred=prepared.deferred,
    )
    # This host's own earlier shares. The farm's receipts have another name.
    evidence = queue_paths(repo).evidence
    receipts = (
        path
        for share in ("", f"{POSTSUBMIT_FALLBACK_EVIDENCE_DIRECTORY}/")
        for group in ("", "postsubmit-rest-*/")
        for path in evidence.glob(f"*.postsubmit.d/*/{share}{group}receipt.heavy.json")
    )
    runtime = replace(
        runtime,
        output_dir=output,
        receipt_path=output / "receipt.json",
        passes=passed_peaks(gates, receipts, repo=repo, mode=LandingMode.POSTSUBMIT),
    )
    run_selected_gates(gates, runtime, [], keep_going=True)
    from tools.molt_dev_gates import display, junit_path

    for ordinal, gate in enumerate(gates, start=1):
        passed_log = runtime.passed_logs.get(display(gate.command))
        if gate_runs_pytest(gate, repo=repo) and (
            passed_log is None or not junit_path(passed_log.parent, ordinal).is_file()
        ):
            raise DriverError(
                f"passing pytest omitted its JUnit receipt: gate {ordinal}"
            )
    return tuple(item.record() for item in prepared.deferred)


class _FarmShare(NamedTuple):
    routed: tuple[SelectedGate, ...]
    failure: str | None
    # The display forms of the routed gates the farm did not pass.
    failed: tuple[str, ...] = ()
    not_run: tuple[NotRun, ...] = ()


def _run_postsubmit_farm_share(
    repo: Path,
    head: str,
    gates: list[SelectedGate],
    config: GateConfig,
    output: Path,
) -> _FarmShare:
    """Run every postsubmit gate the farm host's OS admits on that host.

    The same routing as the try run (docs/design/trunk_loop.md): a gate bound
    only to this host's portability cells stays here; every other gate runs on
    the selected Linux worker with keep-going, so one run still reports all of
    main's failures. The farm's gate logs and JUnit are copied to
    ``output/farm``, an evidence root every postsubmit reader inventories.
    """
    from tools.molt_dev_gates import FARM_EVIDENCE_DIRECTORY, display, gate_time_summary
    from tools.cross_run import FarmPurpose
    from tools.trunk_landing import run_remote_keep_going

    run = run_remote_keep_going(
        repo,
        head,
        gates,
        config=config,
        purpose=FarmPurpose.POSTSUBMIT,
    )
    host = run.host
    shutil.copytree(run.logs, output / FARM_EVIDENCE_DIRECTORY)
    failure = run.failure
    passed = set(run.passed)
    for ordinal, gate in enumerate(gates):
        if not gate.native_corpus:
            continue
        from tools import keyed_results
        from tools.compat import test_policy
        from tools.molt_dev_gates import gate_logs

        if ordinal in run.deferred:
            raise DriverError("farm deferred the native differential corpus")
        if ordinal in run.not_run:
            continue  # The last measured commit's results stay the newest.
        source = gate_logs(gate, run.log(ordinal))["results.jsonl"]
        programs = test_policy.collect_test_files(
            (gate.argv[-1],), pattern="**/*.py", repo_root=repo
        )
        try:
            counts = keyed_results.publish_base(
                source,
                queue_paths(repo).native_results,
                commit=head,
                programs={path.relative_to(repo).as_posix() for path in programs},
            )
            _step(f"postsubmit native differential {head} on {host} {counts}")
        except keyed_results.LostPass as exc:
            passed.discard(ordinal)
            failure = f"{failure}; {exc}" if failure else str(exc)
    _step(gate_time_summary(run.seconds))
    if run.deferred:
        _step(f"postsubmit: {len(run.deferred)} gate(s) {host} cannot admit run here")
    # Deferred gates stay in the Mac share: only gates the farm ran are routed.
    ran = tuple(
        gate for ordinal, gate in enumerate(gates) if ordinal not in run.deferred
    )
    failed = tuple(
        display(gate.command)
        for ordinal, gate in enumerate(gates)
        if ordinal not in run.deferred
        and ordinal not in run.not_run
        and ordinal not in passed
    )
    return _FarmShare(
        ran,
        failure,
        failed if failure is not None else (),
        tuple(run.not_run.values()),
    )


def _latest_instruction_verdict(repo: Path) -> str | None:
    """The instruction signal's newest verdict line (HF-222), or None.

    The store is keyed by this queue's repository, so another repository's
    records (a test repository's, or another clone's) never appear here.
    """
    from molt import custody_layout
    from tools.instruction_signal import latest_verdict_line, store_of

    if custody_layout.git_directories(repo) is None:
        return None
    return latest_verdict_line(store_of(repo))


def _request_instruction_signal(repo: Path) -> None:
    """Start the per-landing instruction signal for main's head (HF-222 F1).

    The launch is detached and single flight; it never waits for, reads or
    fails on a measurement (tools/PERF_AUTHORITY.md, the instruction signal).
    """
    try:
        # Imported here: a pinned controller copy has no bench/, and this
        # module imports nothing that measures (tools/instruction_signal.py).
        from tools.instruction_signal import request

        _step(request(repo))
    except Exception as exc:  # noqa: BLE001 - the trigger must never fail postsubmit
        _warn(f"instruction signal not started: {type(exc).__name__}: {exc}")


def _reconcile(args: argparse.Namespace, repo: Path) -> None:
    """Retire what landed by any route, once per new main head.

    Postsubmit runs after every fast and queued landing and reaches this only
    for a head it has not qualified, so the sweep runs once per landing and
    never on an idle wake. Main is already published: a failed sweep warns.
    """
    from tools import molt_dev_lanes

    try:
        for line in molt_dev_lanes.reconcile_lanes(
            repo, remote=args.remote, branch=args.branch, now=time.time()
        ):
            _warn(f"reconcile: {line}")
    except (DriverError, OSError, RuntimeError) as exc:
        _warn(f"reconcile after landing failed: {exc}")


def _postsubmit_custody_blocker(sandbox: Path) -> ArtifactGuard | None:
    from molt.memory_guard_paths import active_guard_marker_dir
    from tools.memory_guard_core.active_custody import artifact_guard_records

    # The postsubmit lock excludes other launchers. The guards also cover
    # children that survived an earlier controller's release of that lock.
    sandbox = sandbox.resolve()
    for guard in artifact_guard_records((active_guard_marker_dir(sandbox),)):
        scope = guard.record.artifact_scope
        if scope.checkout in (None, sandbox) or any(
            path.is_relative_to(sandbox) for path in scope.paths
        ):
            return guard
    return None


def _guard_hold(guard: ArtifactGuard) -> PostsubmitHold:
    return PostsubmitHold(
        PostsubmitCustody.GUARD, guard.record.path, guard.reason, guard.release_command
    )


def _unproven_stands(
    repo: Path, head: str, green: str | None, retained: Sequence[Mapping[str, Any]]
) -> bool:
    """Whether ``head`` already has the only answer that a new run could give.

    Its newest verdict names nothing but gates that their class cannot hold.
    That answer is a function of the tip, last green (which selects the gates),
    each class, and each gate's declared floor or its measured stop. All are in
    the verdict. A lost farm or any other stop names no such gate, so its retry
    stays.
    """
    import subprocess

    from tools.trunk_landing import postsubmit_fit

    newest = next((record for record in retained if record["commit"] == head), None)
    if newest is None or not newest.get("not_run") or newest["last_green"] != green:
        return False
    try:
        for item in map(NotRun.from_record, newest["not_run"]):
            floor, held = postsubmit_fit(repo, head, item.gate, item.host)
            # A stop measures the class only if the gate held all of it.
            needed = floor if item.stopped_bytes is None else held
            if (needed, held) != (item.floor_bytes, item.class_bytes):
                return False
    except (
        DriverError,
        OSError,
        RuntimeError,
        ValueError,
        subprocess.SubprocessError,
    ) as exc:
        _warn(f"cannot read the class of an unproven gate, so main runs again: {exc}")
        return False
    _warn(
        f"{newest['error']}\nnothing changed since {newest['receipt']}; not run again"
    )
    return True


def _postsubmit(args: argparse.Namespace, git, paths: QueuePaths) -> PostsubmitStatus:
    from tools.molt_dev_gates import (
        GateCancellation,
        GatesNotRun,
        recorded_flaky_tests,
    )
    from tools.trunk_landing import RemoteGateSuperseded
    from tools.trunk_landing import RemoteGateCancelled, RemoteGateClosureUnproven

    drv = _driver()
    upstream_ref = f"refs/remotes/{args.remote}/{args.branch}"
    git.fetch(args.remote, args.branch)
    head = drv.require_git_object_id(
        git.rev_parse(upstream_ref), label="postsubmit main"
    )
    _request_instruction_signal(git.repo)
    # A direct push advances main with no landing step; the pass start sees it.
    follow_main(git, head, remote=args.remote, branch=args.branch)
    # The postsubmit lock serializes publication even across controller handoff.
    # Reuse the retained history read for last green. Guest UTC can step back.
    retained = postsubmit_results(paths)
    green = _apply_retained_green(git, retained, upstream_ref, last_green(git))
    sequence = retained[0].get("publication_sequence", 0) + 1 if retained else 1
    if green == head:
        return PostsubmitStatus.GREEN
    if _unproven_stands(git.repo, head, green, retained):
        return PostsubmitStatus.INCONCLUSIVE
    del retained
    if args.pinned_controller is not None:
        from tools.controller_source import controller_key

        if controller_key(git.repo, head) != args.pinned_controller:
            # Main can move between controller admission and this fetch.
            return PostsubmitStatus.CANCELLED
    sandbox_path = paths.postsubmit_sandbox
    run = f"{time.time_ns()}-{os.getpid()}"
    receipt = paths.evidence / f"{head}.{run}.postsubmit-result.json"
    output = paths.evidence / f"{head}.postsubmit.d" / run
    sandbox: Git | None = None
    error = None
    failed: tuple[MainFailure, ...] = ()
    failed_gates: tuple[SelectedGate, ...] = ()
    incomplete = False
    deferred: list[dict] = []
    not_run: tuple[NotRun, ...] = ()
    hold: PostsubmitHold | None = None

    def run_failures() -> tuple[MainFailure, ...]:
        from tools.landing_verdicts import GateMemoryStop, recorded_units
        from tools.molt_dev_gates import gate_runs_pytest

        tests = _postsubmit_failures(output)
        whole_gates = (
            {
                unit.gate
                for unit in recorded_units(output, head)
                if any(isinstance(f.observation, GateMemoryStop) for f in unit.failures)
            }
            if failed_gates and tests
            else set()
        )
        return main_failures(
            tests,
            failed_gates,
            runs_pytest=lambda gate: gate_runs_pytest(gate, repo=sandbox_path),
            whole_gates=whole_gates,
        )

    def read_deferred() -> list[dict]:
        from tools.molt_dev_gates import (
            FARM_EVIDENCE_DIRECTORY,
            POSTSUBMIT_FALLBACK_EVIDENCE_DIRECTORY,
            prerequisite_receipt_path,
        )

        items = []
        for executed in (
            output / "receipt.json",
            output / POSTSUBMIT_FALLBACK_EVIDENCE_DIRECTORY / "receipt.json",
            # The farm worker's executor receipt (trunk_landing).
            output / FARM_EVIDENCE_DIRECTORY / "proof.json",
        ):
            selection = prerequisite_receipt_path(executed)
            if selection.exists():
                items.extend(
                    json.loads(selection.read_text(encoding="utf-8"))["deferred"]
                )
        return items

    try:
        if green is None:
            raise DriverError(
                f"postsubmit needs a verified {LAST_GREEN_REF} for diff-based gates"
            )
        if not git.is_ancestor(green, head):
            raise DriverError(f"{LAST_GREEN_REF} {green} is outside main's history")
        if blocker := _postsubmit_custody_blocker(sandbox_path):
            hold = _guard_hold(blocker)
            raise DriverError(
                f"postsubmit sandbox still in use: {blocker.record.path} "
                f"({blocker.reason}); {blocker.release_command}"
            )
        _reconcile(args, git.repo)
        sandbox = _sandbox_git(sandbox_path, git, head)
        drv._assert_integration_source(sandbox, sandbox.head_sha())
        if sandbox.head_sha() != head:
            sandbox._run(["switch", "--detach", head])
        _step(f"postsubmit main {head} since {green}")
        unproven: GatesNotRun | None = None
        try:
            deferred = list(
                _run_postsubmit_gates(
                    sandbox,
                    head,
                    green,
                    output,
                )
            )
        except GatesNotRun as exc:
            unproven, incomplete = exc, True
        failed = run_failures()
        if failed:
            # This run's own JUnit lists failing tests: a failing test is a
            # failure of main, even when its gate's command passed.
            failure = CandidateFailure("passing gates contain failing pytest reports")
            failure.incomplete = incomplete
            raise failure
        if unproven is not None:
            raise unproven
        state = PostsubmitStatus.GREEN
    except RemoteGateSuperseded as exc:
        state, error = PostsubmitStatus.CANCELLED, str(exc)
    except RemoteGateCancelled as exc:
        state = (
            PostsubmitStatus.CANCELLED
            if git.rev_parse(upstream_ref) != head
            else PostsubmitStatus.INCONCLUSIVE
        )
        error = str(exc)
        if blocker := _postsubmit_custody_blocker(sandbox_path):
            hold = _guard_hold(blocker)
    except RemoteGateClosureUnproven as exc:
        state, error = PostsubmitStatus.INCONCLUSIVE, str(exc)
        action = shlex.join(
            (
                "uv",
                "run",
                "--no-project",
                "python",
                "-B",
                "tools/venv_exec.py",
                "python",
                "tools/trunk_loop.py",
                "cancel",
                "--record",
                str(exc.record_path),
                "--reason",
                "resolve blocked postsubmit custody",
            )
        )
        hold = PostsubmitHold(PostsubmitCustody.FARM, exc.record_path, error, action)
    except GateCancellation as exc:
        if exc.unresolved and (blocker := _postsubmit_custody_blocker(sandbox_path)):
            hold = _guard_hold(blocker)
        state = (
            PostsubmitStatus.CANCELLED
            if git.rev_parse(upstream_ref) != head
            else PostsubmitStatus.INCONCLUSIVE
        )
        error = str(exc)
    except GateFailure as exc:
        if not exc.clean_closure and (
            blocker := _postsubmit_custody_blocker(sandbox_path)
        ):
            hold = _guard_hold(blocker)
        state = (
            PostsubmitStatus.RED if exc.clean_closure else PostsubmitStatus.INCONCLUSIVE
        )
        error = (
            str(exc)
            if exc.clean_closure
            else f"gate failure without clean runner closure: {exc}"
        )
        failed_gates = (
            tuple(SelectedGate.from_record(gate) for gate in exc.failed_gates)
            if exc.clean_closure
            else ()
        )
        incomplete = exc.clean_closure and exc.incomplete
    except CandidateFailure as exc:
        # Main's own commits decided this failure (a gate failed for its own
        # reason, or main's gate policy is invalid).
        state, error = PostsubmitStatus.RED, str(exc)
        incomplete = exc.incomplete
        failed_gates = tuple(
            SelectedGate.from_record(gate) for gate in exc.failed_gates
        )
    except GatesNotRun as exc:
        state, error, not_run = PostsubmitStatus.INCONCLUSIVE, str(exc), exc.not_run
    except (DriverError, OSError, ValueError) as exc:
        # A runner, guard or storage stop cannot implicate main's commits.
        state, error = PostsubmitStatus.INCONCLUSIVE, str(exc)
    # A forward publication leaves the tested commit on main. A rewrite
    # cannot supply either a green baseline or red obligations for main.
    if state in DECISIVE_POSTSUBMIT:
        try:
            latest = git.rev_parse(upstream_ref)
            if latest != head and not git.is_ancestor(head, latest):
                state = PostsubmitStatus.CANCELLED
                error = f"{upstream_ref} no longer contains {head}"
        except (DriverError, OSError) as exc:
            state, error = PostsubmitStatus.INCONCLUSIVE, str(exc)
    if state is PostsubmitStatus.CANCELLED:
        incomplete = True
    if hold is not None:
        # Publish while holding the runner flock. The durable custody lock
        # survives runner exit and blocks every subsequent sandbox admission.
        write_exact(paths.postsubmit_hold, hold.record())
        state = PostsubmitStatus.CUSTODY_BLOCKED
    if state not in (PostsubmitStatus.GREEN, PostsubmitStatus.CANCELLED):
        try:
            deferred = read_deferred()
            failed = run_failures()
        except (DriverError, OSError, ValueError) as exc:
            # The receipt records the read error; the verdict stands.
            error = f"{error}; {exc}"
    suspects, reverts = (
        _postsubmit_reverts(git, head, green)
        if state is PostsubmitStatus.RED
        else ([], [])
    )
    verdict = {
        "schema": POSTSUBMIT_SCHEMA,
        "mode": LandingMode.POSTSUBMIT.value,
        "status": state.value,
        "commit": head,
        "last_green": green,
        "publication_sequence": sequence,
        "finished_at": _now(),
        "failures": [failure.record() for failure in failed],
        # An interrupted pass may have observed only a subset of failures.
        "failures_complete": not incomplete,
        "flaky_tests": sorted(recorded_flaky_tests(output)),
        "suspects": suspects,
        "revert_commands": reverts,
        "culprit": None,
        "error": error,
        "receipt": str(receipt),
        "gate_output": str(output),
        "deferred": deferred,
        # Set only when these gates alone kept the verdict from green.
        "not_run": [item.record() for item in not_run],
    }
    if hold is not None:
        verdict["custody"] = hold.record()
    write_exact(receipt, verdict)
    match state:
        case PostsubmitStatus.GREEN:
            # A worker that loses its receipt write must leave main owing a
            # verdict. Move the ref only after that exact verdict is visible.
            assert green is not None  # required before execution
            if refused := _advance_last_green(git, upstream_ref, head, green):
                _warn(f"postsubmit verdict retained at {receipt}; {refused}")
            else:
                _ok(
                    f"postsubmit runnable commands passed; {len(deferred)} deferred (unproven here); {LAST_GREEN_REF} advanced to {head}"
                )
        case PostsubmitStatus.RED:
            _fail(
                f"main red at {head}: {error}; failures: {', '.join(failure.name for failure in failed) or 'see gate receipts'}"
            )
            _warn("suspect commits since last green: " + ", ".join(suspects))
            _warn(
                "restore last green:\n" + "\n".join(reverts)
                if reverts
                else "no last-green ref: no proven restore target"
            )
            if (
                green is not None
                and sandbox is not None
                and failed
                and git.rev_parse(upstream_ref) == head
            ):
                try:
                    culprit = find_and_revert_culprit(
                        git,
                        sandbox,
                        green,
                        head,
                        _culprit_failures(output, failed),
                        evidence=output / "culprit",
                        remote=args.remote,
                        branch=args.branch,
                    )
                except (DriverError, OSError, ValueError) as exc:
                    culprit = {
                        "culprit": None,
                        "reverted": None,
                        "reason": f"culprit probe inconclusive: {exc}",
                    }
                if blocker := _postsubmit_custody_blocker(sandbox.repo):
                    hold = _guard_hold(blocker)
                    write_exact(paths.postsubmit_hold, hold.record())
                    verdict["custody"] = hold.record()
                    reason = culprit.get("reason")
                    culprit["reason"] = f"{reason}. {hold.path}: {hold.reason}"
                else:
                    sandbox._run(["switch", "--detach", "--quiet", head], check=False)
                write_exact(receipt, {**verdict, "culprit": culprit})
        case PostsubmitStatus.CANCELLED:
            _step(f"postsubmit cancelled at {head}; {error}; receipt {receipt}")
        case PostsubmitStatus.INCONCLUSIVE:
            _warn(f"postsubmit inconclusive at {head}: {error}; receipt {receipt}")
        case PostsubmitStatus.CUSTODY_BLOCKED:
            _warn(f"postsubmit paused at {head}, receipt {receipt}")
        case _:
            assert_never(state)
    return state


@dataclass(frozen=True)
class LandingRequest:
    id: str
    head: str
    worktree: str
    branch: str | None
    enqueued_at: str

    @classmethod
    def load(cls, path: Path) -> "LandingRequest":
        data = json.loads(path.read_text(encoding="utf-8"))
        if data.get("schema") != REQUEST_SCHEMA:
            raise ValueError(
                f"{path} is not a {REQUEST_SCHEMA} record; preserve it and reconcile "
                "the old request under the queue runner lock before retrying"
            )
        return cls(
            id=str(data["id"]),
            head=str(data["head"]),
            worktree=str(data["worktree"]),
            branch=data["branch"],
            enqueued_at=str(data["enqueued_at"]),
        )


@dataclass(frozen=True)
class QueuePaths:
    root: Path
    sandbox: Path
    evidence: Path

    @classmethod
    def of(cls, common_dir: Path, *, primary_checkout: Path) -> "QueuePaths":
        return cls(
            common_dir / "molt" / "landing-queue",
            storage_path(primary_checkout, "landing-sandbox", common_dir=common_dir),
            storage_path(
                primary_checkout, "integration-receipts", common_dir=common_dir
            ),
        )

    @property
    def native_results(self) -> Path:
        return self.evidence / "keyed-native.jsonl"

    @property
    def requests(self) -> Path:
        return self.root / "requests"

    @property
    def results(self) -> Path:
        return self.root / "results"

    @property
    def plan(self) -> Path:
        return self.root / "plan.json"

    @property
    def tested(self) -> Path:
        """The batch that passed its gates before main moved under its push."""
        return self.root / "tested.json"

    @property
    def runner_lock(self) -> Path:
        return self.root / "runner.lock"

    @property
    def postsubmit_sandbox(self) -> Path:
        """Postsubmit's own worktree: its Cargo target is never a landing's."""
        from molt.custody_layout import postsubmit_sandbox_path

        return postsubmit_sandbox_path(
            self.root.parents[1], landing_sandbox=self.sandbox
        )

    @property
    def postsubmit_lock(self) -> Path:
        return self.root / "postsubmit.lock"

    @property
    def postsubmit_hold(self) -> Path:
        return self.root / "postsubmit-hold.json"

    @property
    def runners(self) -> Path:
        return self.root / "runners"


def _now() -> str:
    return datetime.now(UTC).isoformat()


def _write_json(path: Path, data: object) -> None:
    """Publish one record whole: a reader sees the old file or the new one."""

    path.parent.mkdir(parents=True, exist_ok=True)
    handle, staging = tempfile.mkstemp(prefix=f".{path.name}.", dir=path.parent)
    try:
        with os.fdopen(handle, "w", encoding="utf-8") as stream:
            json.dump(data, stream, indent=2, sort_keys=True)
            stream.write("\n")
        os.replace(staging, path)
    except BaseException:
        Path(staging).unlink(missing_ok=True)
        raise


def enqueue(
    paths: QueuePaths,
    *,
    head: str,
    worktree: Path,
    branch: str | None,
) -> LandingRequest:
    # Only producers serialize. A runner can keep serving earlier requests
    # while an enqueue assigns the next position and publishes it atomically.
    drv = _driver()
    try:
        lock = drv._acquire_file_lock(
            paths.root / "enqueue.lock",
            timeout_s=RUNNER_LOCK_WAIT_S,
            timeout_message="another landing is still publishing its request",
        )
    except FileLockTimeout as exc:
        raise DriverError(str(exc)) from exc
    try:
        now = datetime.now(UTC)
        request = LandingRequest(
            id=_next_request_id(paths, head, now),
            head=head,
            worktree=str(worktree),
            branch=branch,
            enqueued_at=now.isoformat(),
        )
        _write_json(
            paths.requests / f"{request.id}.json",
            {"schema": REQUEST_SCHEMA, **asdict(request)},
        )
        return request
    finally:
        drv._release_file_lock(lock)


def _next_request_id(paths: QueuePaths, head: str, now: datetime) -> str:
    """Advance past the live tail even when UTC repeats or moves backwards."""
    stamp_format = "%Y%m%dT%H%M%S%fZ"
    tail = max(paths.requests.glob("*.json"), default=None)
    tick = timedelta(microseconds=1)
    if tail is not None:
        stamp, _, _ = tail.stem.partition("-")
        if stamp >= now.strftime(stamp_format):
            now = datetime.strptime(stamp, stamp_format).replace(tzinfo=UTC) + tick
    # A repeated submission after closure must not inherit a retained result.
    while True:
        request_id = f"{now.strftime(stamp_format)}-{head[:12]}"
        if not (paths.results / f"{request_id}.json").exists():
            return request_id
        now += tick


def pending(paths: QueuePaths) -> list[LandingRequest]:
    """Requests in queue order by their producer-assigned stamps.

    A request with a result is closed even while its request file remains:
    ``record_result`` publishes the result before it removes the request, so
    a runner stopped between the two leaves both (``finish_interrupted_closes``).
    """

    if not paths.requests.is_dir():
        return []
    return [
        LandingRequest.load(path)
        for path in sorted(paths.requests.glob("*.json"))
        if not path.name.startswith(".") and not (paths.results / path.name).is_file()
    ]


def finish_interrupted_closes(paths: QueuePaths) -> list[str]:
    """Remove the request file of every request that already has a result.

    The caller holds the runner lock. Returns the request ids it closed.
    """

    if not paths.requests.is_dir():
        return []
    closed = []
    for path in sorted(paths.requests.glob("*.json")):
        if not path.name.startswith(".") and (paths.results / path.name).is_file():
            path.unlink(missing_ok=True)
            closed.append(path.stem)
    return closed


def record_result(
    paths: QueuePaths,
    request: LandingRequest,
    *,
    status: LandingStatus,
    detail: str,
    landed: str | None = None,
    stop: tuple[str, str] | None = None,
) -> None:
    """Close one request: its result first, then its removal from the queue.

    A request closes exactly once: the result is published without replacing
    an existing one, so a second close fails instead of rewriting history.
    A STOPPED result, and only that one, names its ``stop``: (stage, reason).
    """

    if (status is LandingStatus.STOPPED) != (stop is not None):
        raise ValueError(f"only a stopped result names a stop: {status}, {stop}")

    from molt.file_publication import durable_publish_exclusive

    result = paths.results / f"{request.id}.json"
    result.parent.mkdir(parents=True, exist_ok=True)
    handle, staging = tempfile.mkstemp(prefix=f".{result.name}.", dir=result.parent)
    try:
        with os.fdopen(handle, "w", encoding="utf-8") as stream:
            json.dump(
                {
                    "schema": RESULT_SCHEMA,
                    "request": asdict(request),
                    "status": status,
                    "landed": landed,
                    "detail": detail,
                    "recorded_at": _now(),
                    **(
                        {"stop": {"stage": stop[0], "reason": stop[1]}}
                        if stop is not None
                        else {}
                    ),
                },
                stream,
                indent=2,
                sort_keys=True,
            )
            stream.write("\n")
        try:
            durable_publish_exclusive(Path(staging), result)
        except FileExistsError as exc:
            existing = read_result(paths, request.id) or {}
            raise DriverError(
                f"landing request {request.id} is already closed "
                f"({existing.get('status', 'unreadable')}); "
                f"refusing to record {status} over it"
            ) from exc
    finally:
        Path(staging).unlink(missing_ok=True)
    (paths.requests / f"{request.id}.json").unlink(missing_ok=True)


def read_result(paths: QueuePaths, request_id: str) -> dict | None:
    path = paths.results / f"{request_id}.json"
    if not path.is_file():
        return None
    return json.loads(path.read_text(encoding="utf-8"))


class QueueActivity(NamedTuple):
    recent: list[dict]
    stall: str | None


def queue_activity(
    paths: QueuePaths,
    requests: Sequence[LandingRequest] = (),
    *,
    limit: int | None = None,
) -> QueueActivity:
    """Read completion order and last publication together, retaining only K results."""
    if limit is not None and limit < 0:
        raise DriverError("--recent must be non-negative", code=EXIT_USAGE)
    now = datetime.now(UTC)
    since = min((datetime.fromisoformat(r.enqueued_at) for r in requests), default=now)
    threshold = timedelta(minutes=30)

    def records() -> Iterator[dict]:
        nonlocal since
        for path in paths.results.glob("*.json"):
            if path.name.startswith("."):
                continue
            item = json.loads(path.read_text(encoding="utf-8"))
            if item.get("status") == LandingStatus.LANDED:
                since = max(since, datetime.fromisoformat(item["recorded_at"]))
            yield item

    def completion_key(result):
        return (
            datetime.fromisoformat(result["recorded_at"]),
            result["request"]["id"],
        )

    if limit == 0 and now - since >= threshold:
        # Even without recent results a publication can disprove a stall.
        for _ in records():
            if now - since < threshold:
                break
    selected = (
        records() if limit is None else nlargest(limit, records(), key=completion_key)
    )
    recent = sorted(selected, key=completion_key)
    stall = None
    if now - since >= threshold:
        stall = _queue_stall(paths, len(requests), now - since)
    return QueueActivity(recent, stall)


def withdraw(paths: QueuePaths, request_id: str, *, reason: str) -> LandingRequest:
    """Close a pending request without testing it.

    The caller holds the runner lock, which a runner holds for each batch, so
    no batch is testing the request; ``next_batch`` drops a withdrawn id from a
    bisection plan.
    """

    request = next((item for item in pending(paths) if item.id == request_id), None)
    if request is None:
        raise DriverError(f"{request_id} is not a pending landing request")
    record_result(paths, request, status=LandingStatus.WITHDRAWN, detail=reason)
    return request


# --------------------------------------------------------------------------
# Batches and bisection
# --------------------------------------------------------------------------


def _git_reader(git: Git) -> Callable[[list[str]], str]:
    # changed_paths reads NUL-framed stdout; Git._run raises DriverError.
    def run_git(args: list[str]) -> str:
        return git._run(args).stdout

    return run_git


def head_class(git: Git, upstream: str, head: str) -> LandingClass:
    """The class of ``head``'s change since its merge base with ``upstream``.

    Always computed from Git, never stored with the request.
    """
    run_git = _git_reader(git)
    base = git_identity.merge_base(head, upstream, run_git=run_git)
    return landing_class(git_identity.changed_paths(base, head, run_git=run_git))


def head_closes_rows(git: Git, upstream: str, head: str) -> bool:
    """Whether a row open at the merge base is not open at ``head``.

    A closing ledger lane keeps its place, so it cannot overtake a code lane
    that still cites the row. ``Git._run`` raises ``DriverError`` when the
    ledger is missing at either revision.
    """
    base = git_identity.merge_base(head, upstream, run_git=_git_reader(git))

    def open_keys(revision: str) -> frozenset[str]:
        text = git._run(
            ["show", f"{revision}:{finding_status.LEDGER_PATH.as_posix()}"]
        ).stdout
        return frozenset(finding_status.project(text).open_keys)

    return bool(open_keys(base) - open_keys(head))


@dataclass(frozen=True)
class RequestOrder:
    """How one ready request orders in ``next_batch``; computed per batch."""

    landing_class: LandingClass
    closes_rows: bool  # False for every CODE request; computed only for LEDGER


def classify_ready(
    git: Git, upstream: str, ready: Sequence[LandingRequest]
) -> tuple[dict[str, RequestOrder], list[tuple[LandingRequest, DriverError]]]:
    """The order of each ready request by id, and the requests Git could not
    classify with their error (for example a head without history in common
    with ``upstream``)."""

    order: dict[str, RequestOrder] = {}
    failed: list[tuple[LandingRequest, DriverError]] = []
    for request in ready:
        try:
            kind = head_class(git, upstream, request.head)
            closes = kind is LandingClass.LEDGER and head_closes_rows(
                git, upstream, request.head
            )
        except DriverError as exc:
            failed.append((request, exc))
            continue
        order[request.id] = RequestOrder(kind, closes)
    return order, failed


def _order_rank(order: RequestOrder) -> int:
    """Non-closing ledger requests first; every other request after them."""
    return (
        0 if order.landing_class is LandingClass.LEDGER and not order.closes_rows else 1
    )


def next_batch(
    paths: QueuePaths,
    ready: Sequence[LandingRequest],
    *,
    order: Mapping[str, RequestOrder],
) -> list[LandingRequest]:
    """The batch to test next: the bisection plan's head, else the queue's head.

    The plan survives the runner's hand-off between processes. A planned id
    that is no longer pending (landed, failed or withdrawn) drops out of it;
    ``order`` is never consulted for a planned batch. A fresh batch takes the
    whole ready set in queue order. Only a failed candidate splits it.
    """

    by_id = {request.id: request for request in ready}
    groups: list[list[str]] = []
    if paths.plan.is_file():
        data = json.loads(paths.plan.read_text(encoding="utf-8"))
        if data.get("schema") == PLAN_SCHEMA:
            groups = [
                [request_id for request_id in group if request_id in by_id]
                for group in data["groups"]
            ]
    groups = [group for group in groups if group]
    if groups:
        _write_plan(paths, groups)
        return [by_id[request_id] for request_id in groups[0]]
    paths.plan.unlink(missing_ok=True)
    # sorted() is stable, so each rank keeps enqueue order.
    return sorted(ready, key=lambda request: _order_rank(order[request.id]))


def _write_plan(paths: QueuePaths, groups: list[list[str]]) -> None:
    if groups:
        _write_json(paths.plan, {"schema": PLAN_SCHEMA, "groups": groups})
    else:
        paths.plan.unlink(missing_ok=True)


def _remaining_groups(
    paths: QueuePaths, batch: Sequence[LandingRequest]
) -> list[list[str]]:
    if not paths.plan.is_file():
        return []
    groups = json.loads(paths.plan.read_text(encoding="utf-8"))["groups"]
    ids = [request.id for request in batch]
    return groups[1:] if groups and groups[0] == ids else groups


def bisect(
    paths: QueuePaths,
    batch: Sequence[LandingRequest],
    failed: Sequence[LandingRequest],
) -> None:
    """Split the lanes of a failed batch: the first half runs next.

    ``batch`` is the planned group that ran; ``failed`` is the part of it that
    applied and failed, after conflicting lanes left it.
    """

    middle = len(failed) // 2
    halves = [
        [request.id for request in failed[:middle]],
        [request.id for request in failed[middle:]],
    ]
    _write_plan(paths, halves + _remaining_groups(paths, batch))


def retire_batch_plan(paths: QueuePaths, batch: Sequence[LandingRequest]) -> None:
    _write_plan(paths, _remaining_groups(paths, batch))
    paths.tested.unlink(missing_ok=True)


def _batch_key(batch: Sequence[LandingRequest]) -> list[list[str]]:
    return [[request.id, request.head] for request in batch]


def record_tested(
    paths: QueuePaths, batch: Sequence[LandingRequest], *, tree: str, base: str
) -> None:
    """Keep the (tree, base) of a batch with reusable gate evidence."""
    _write_json(
        paths.tested,
        {
            "schema": TESTED_SCHEMA,
            "requests": _batch_key(batch),
            "tree": tree,
            "base": base,
        },
    )


def tested_receipt(
    paths: QueuePaths, batch: Sequence[LandingRequest]
) -> tuple[str, str] | None:
    """The (tree, base) an earlier run of exactly this batch tested, if any."""
    try:
        data = json.loads(paths.tested.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return None
    if (
        not isinstance(data, dict)
        or data.get("schema") != TESTED_SCHEMA
        or data.get("requests") != _batch_key(batch)
    ):
        return None
    return str(data["tree"]), str(data["base"])


# --------------------------------------------------------------------------
# One batch
# --------------------------------------------------------------------------


@dataclass(frozen=True)
class Candidate:
    included: tuple[LandingRequest, ...]
    conflicted: tuple[tuple[LandingRequest, str], ...]


GitRunner = Callable[[Sequence[str]], "GitResult"]


@dataclass(frozen=True)
class GitResult:
    returncode: int
    stdout: str
    stderr: str


def build_candidate(
    run_git: GitRunner, upstream: str, batch: Sequence[LandingRequest]
) -> Candidate:
    """Merge each immutable lane tip onto upstream in queue order.

    A lane that does not apply on top of the lanes ahead of it is reported and
    left out; the rest keep their order. Materialize an up-to-date first lane
    directly, without rewriting unchanged inputs through an older upstream.
    """

    def git(*args: str) -> GitResult:
        result = run_git(list(args))
        if result.returncode != 0:
            raise DriverError(
                f"git {' '.join(args)} failed in the landing sandbox: "
                f"{result.stderr.strip() or result.stdout.strip()}"
            )
        return result

    first = batch[0] if batch else None
    direct = False
    if first is not None and first.head != upstream:
        ancestry = run_git(["merge-base", "--is-ancestor", upstream, first.head])
        if ancestry.returncode not in (0, 1):
            raise DriverError(
                "cannot establish enrolled lane's upstream ancestry: "
                + (ancestry.stderr.strip() or ancestry.stdout.strip())
            )
        direct = ancestry.returncode == 0
    target = first.head if first is not None and direct else upstream
    git("checkout", "--quiet", "--detach", "--force", target)
    # Ignored files (.venv, target/, node_modules) stay warm between batches.
    git("clean", "-ffd", "--quiet")
    included: list[LandingRequest] = []
    conflicted: list[tuple[LandingRequest, str]] = []
    if direct:
        assert first is not None
        # Citation resolution amends this dedicated candidate, never the
        # immutable enrolled source. Ordinary commit hooks remain active.
        git("commit", "--quiet", "--allow-empty", "-m", f"Integrate {first.head}")
        observed = git(
            "rev-parse", f"{first.head}^{{tree}}", "HEAD^{tree}", "HEAD^@"
        ).stdout.splitlines()
        if (
            len(observed) != 3
            or observed[0] != observed[1]
            or observed[2] != first.head
        ):
            raise DriverError(
                "direct landing candidate changed the enrolled source tree or ancestry"
            )
        included.append(first)
    for request in batch[1:] if direct else batch:
        before = git("rev-parse", "HEAD").stdout.strip()
        # Preserve the source DAG and manual merge resolutions. A forced merge
        # also keeps request.head ancestral when integrate amends the batch tip
        # to resolve its change citations.
        replay = run_git(["merge", "--no-ff", "--no-edit", request.head])
        if replay.returncode != 0:
            from tools.generated_merge import (
                GeneratedMergeError,
                resolve_generated_merge,
            )

            try:
                if resolve_generated_merge(run_git):
                    included.append(request)
                    continue
            except (GeneratedMergeError, OSError, ValueError) as exc:
                replay = GitResult(replay.returncode, replay.stdout, str(exc))
        if replay.returncode != 0:
            merging = run_git(["rev-parse", "--quiet", "--verify", "MERGE_HEAD"])
            culprits = conflict_culprits(run_git, before, request.head)
            if merging.returncode == 0:
                git("merge", "--abort")
            elif merging.returncode != 1:
                raise DriverError("cannot inspect failed merge in the landing sandbox")
            if (
                git("rev-parse", "HEAD").stdout.strip() != before
                or git("status", "--porcelain").stdout.strip()
            ):
                raise DriverError(
                    "failed merge did not restore the preceding candidate"
                )
            conflicted.append(
                (
                    request,
                    (
                        f"conflicts with {culprits}; merge origin/main into the "
                        "lane, resolve, and land again\n"
                        if culprits
                        else ""
                    )
                    + "does not apply on main and the lanes ahead of it: "
                    + (replay.stderr.strip() or replay.stdout.strip()),
                )
            )
            continue
        included.append(request)
    return Candidate(included=tuple(included), conflicted=tuple(conflicted))


def conflict_culprits(run_git: GitRunner, candidate: str, lane: str) -> str:
    """Name each conflicted file of a failed merge and the candidate commit
    that last changed it since the lane's merge base, as one line:
    ``<sha> <subject> (<file>)``; empty when Git cannot say."""
    unmerged = run_git(["diff", "--name-only", "--diff-filter=U", "-z"])
    if unmerged.returncode != 0:
        return ""
    files = [name for name in unmerged.stdout.split("\0") if name]
    base = run_git(["merge-base", candidate, lane])
    if base.returncode != 0 or not files:
        return ""
    named: list[str] = []
    for name in files[:5]:
        last = run_git(
            [
                "log",
                "-1",
                "--format=%h %s",
                f"{base.stdout.strip()}..{candidate}",
                "--",
                name,
            ]
        )
        commit = last.stdout.strip() if last.returncode == 0 else ""
        named.append(f"{commit or 'an unknown commit'} ({name})")
    if len(files) > 5:
        named.append(f"{len(files) - 5} more file(s)")
    return "; ".join(named)


def retire_old_records(paths: QueuePaths, *, now: float) -> None:
    """Bound the queue's own records; a live runner and a pending request stay."""

    if paths.runners.is_dir():
        finished = sorted(
            (entry for entry in paths.runners.iterdir() if (entry / "rc").is_file()),
            key=lambda entry: (entry / "rc").stat().st_mtime,
            reverse=True,
        )
        for entry in finished[RUNNER_LOGS_KEPT:]:
            from molt.checkout_state import compact_evidence

            compact_evidence(
                entry, paths.evidence / "queue", kind="integration-receipts"
            )
    # Results are small coordination records and retain the landing signal.


# --------------------------------------------------------------------------
# Commands: land, queue run, queue status
# --------------------------------------------------------------------------


def queue_paths(repo: Path) -> QueuePaths:
    """The landing queue of ``repo``'s Git common directory, which every
    worktree of the checkout shares."""

    drv = _driver()
    common_dir = drv._git_common_directory(repo)
    if common_dir is None:
        raise DriverError("cannot resolve the Git common directory for the queue")
    primary_checkout = drv._main_worktree(drv.Git(repo))
    if primary_checkout is None:
        raise DriverError("cannot resolve the primary checkout for the queue sandbox")
    return QueuePaths.of(common_dir, primary_checkout=primary_checkout)


class LandingRefusalReason(StrEnum):
    """Why ``land`` refuses a lane before it queues it."""

    LEDGER_PENDING = "ledger-pending"
    LEDGER_MISSING = "ledger-missing"


class LandingRefusal(DriverError):
    """``land`` refused the lane; nothing is queued and ``land`` exits EXIT_FAIL."""

    def __init__(self, reason: LandingRefusalReason, detail: str) -> None:
        self.reason = reason
        super().__init__(f"{reason.value}: {detail}")


def refuse_second_ledger_writer(
    git: Git, paths: QueuePaths, *, upstream: str, head: str
) -> None:
    """Keep one ledger writer in flight: refuse a ledger lane while one waits.

    Only the integrator submits ledger lanes (HF-711), so the check and the
    enqueue take no lock. A code lane is never refused here. A pending request
    that cannot be classified is ignored; the runner records it failed.
    """
    if head_class(git, upstream, head) is not LandingClass.LEDGER:
        return
    ledger = finding_status.LEDGER_PATH.as_posix()
    if git._run(["cat-file", "-e", f"{head}:{ledger}"], check=False).returncode:
        raise LandingRefusal(LandingRefusalReason.LEDGER_MISSING, head)
    order, _unclassified = classify_ready(git, upstream, pending(paths))
    for request_id, item in order.items():
        if item.landing_class is LandingClass.LEDGER:
            raise LandingRefusal(LandingRefusalReason.LEDGER_PENDING, request_id)


def _warn_donors(git: Git, head: str, upstream: str) -> None:
    """Name every unlanded branch that duplicates this landing's work."""
    from tools.molt_dev_change_ids import unlanded_donors

    for line in unlanded_donors(git, head, upstream):
        _warn(f"duplicate work: {line}")


def cmd_land(args: argparse.Namespace) -> int:
    if args.fast:
        from tools.molt_dev_land_fast import cmd_land_fast

        return cmd_land_fast(args)
    if getattr(args, "owner_approval", None) is not None:
        raise DriverError("--owner-approval requires land --fast")
    if args.subject is not None or args.no_push or args.dry_run or args.keep_going:
        raise DriverError(
            "--subject, --no-push, --keep-going and --dry-run belong to land --fast"
        )
    drv = _driver()
    repo = Path(args.repo).resolve()
    git = drv.Git(repo)
    head = drv.require_git_object_id(git.head_sha(), label="landing source")
    drv._assert_integration_source(git, head)
    git.fetch(args.remote, args.branch)
    upstream = git.rev_parse(f"{args.remote}/{args.branch}")
    paths = queue_paths(repo)
    branch = git.symbolic_head()
    managed = (branch or "").startswith("lane/")
    already_landed = git.is_ancestor(head, upstream)
    _warn_donors(git, head, upstream)
    if not already_landed and not args.no_precheck:
        from tools.molt_dev_precheck import merge_main

        head = merge_main(git, repo, upstream)
    if managed:
        from tools.molt_dev_lanes import validate_lane_handoff

        # A merged dependency refresh leaves the lane's inputs stale.
        for item in validate_lane_handoff(git, branch, repo, head, provision=True):
            if item.provisioned:
                _ok(f"{item.name}: provisioned ({item.seconds:.2f} s)")
    elif already_landed:
        _ok(
            f"{git.short(head)} is already on {args.remote}/{args.branch}; checkout retained"
        )
        return EXIT_OK
    if not already_landed and not args.no_precheck:
        from tools.molt_dev_gates import GateVerdict
        from tools.molt_dev_precheck import (
            PrecheckMode,
            precheck_landing,
            repair_landing,
        )

        session_id = os.environ.get("MOLT_SESSION_ID", "devtool")
        # The repair commit is the lane's new tip; the precheck and the
        # request take it, never the stale tip.
        head = repair_landing(
            git, repo, head=head, upstream=upstream, session_id=session_id
        )
        from tools.consumer_gate import proven_gates

        precheck = precheck_landing(
            git,
            repo,
            head=head,
            upstream=upstream,
            session_id=session_id,
            request=PrecheckMode.CHECK if args.precheck_only else PrecheckMode.ENROLL,
            # The consumer gate ran these on this exact tree before commit.
            proven=proven_gates(repo, git.rev_parse(f"{head}^{{tree}}"), exact=True),
        )
        if precheck.verdict is not GateVerdict.PASSED:
            _fail(f"precheck incomplete for {git.short(head)}; nothing queued")
            return EXIT_FAIL
    if args.static_only:
        _ok(
            f"{git.short(head)} is already on {args.remote}/{args.branch}; nothing to check"
            if already_landed
            else f"static gates passed for {git.short(head)}; no try run, nothing queued"
        )
        return EXIT_OK
    if args.precheck_only:
        # A worker's handoff check: the same controller, selection and gate
        # environment as a landing, and no queue state or runner.
        _ok(
            f"{git.short(head)} is already on {args.remote}/{args.branch}; nothing to check"
            if already_landed
            else f"precheck passed for {git.short(head)}; nothing queued"
        )
        return EXIT_OK
    if args.candidate_controller and not _runner_lock_free(paths.runner_lock):
        # A running runner is main's pinned controller: it would take this
        # request and refuse the candidate's own plan, so queue nothing.
        _fail(
            "a landing runner holds the queue, and it would land this request "
            "with main's controller; wait until `molt_dev.py queue status` "
            "shows it idle, then run land --candidate-controller again"
        )
        return EXIT_FAIL
    # After the repair and the precheck, and also with --no-precheck.
    refuse_second_ledger_writer(git, paths, upstream=upstream, head=head)
    request = enqueue(paths, head=head, worktree=repo, branch=branch)
    position = [item.id for item in pending(paths)].index(request.id) + 1
    _ok(f"queued {request.id} (position {position}); the runner lands it")
    if managed:
        _step("lane custody handed to the runner; stop editing until its result closes")
    main_checkout = drv._main_worktree(git)
    if main_checkout is None:
        raise DriverError(
            "cannot find the main worktree to run the landing runner from"
        )
    # The runner outlives every lane it retires, so it runs from the main
    # worktree; it only fetches there.
    _start_queue_runner(paths, main_checkout, args)
    if not args.wait:
        return EXIT_OK
    return _await_landing(paths, request.id)


def _runner_lock_free(lock: Path) -> bool:
    """A shared liveness probe excludes writers, never another probe."""
    drv = _driver()
    probe = drv._try_acquire_file_lock(lock, shared=True)
    if probe is None:
        return False
    drv._release_file_lock(probe)
    return True


RUNNER_LOCK_WAIT_S = 2.0


def _take_runner_lock(lock: Path) -> _FileLockHandle | None:
    """Wait out brief shared probes so no publication loses its only writer."""
    try:
        return _driver()._acquire_file_lock(
            lock,
            timeout_s=RUNNER_LOCK_WAIT_S,
            timeout_message=f"a runner holds {lock}",
        )
    except FileLockTimeout:
        return None


def _driver_path(driver: ModuleType) -> Path:
    source = driver.__file__
    if source is None:
        raise DriverError("integration driver has no source file")
    return Path(source).resolve()


def _runner_args(
    args: argparse.Namespace, command: Literal["run", "postsubmit"]
) -> list[str]:
    return ["queue", command, "--remote", args.remote, "--branch", args.branch]


def _start_queue_runner(
    paths: QueuePaths, repo: Path, args: argparse.Namespace
) -> None:
    """Start a runner unless one holds the runner lock; the lock decides."""
    drv = _driver()
    if not _runner_lock_free(paths.runner_lock):
        _ok("a landing runner is active; it takes this request")
        return
    name = "runner-" + datetime.now(UTC).strftime("%Y%m%dT%H%M%S%fZ")
    if args.candidate_controller:
        source = _driver_path(drv).parents[1]
        common_dir = drv._git_common_directory(repo)
        if common_dir is None:
            raise DriverError("cannot resolve candidate runner's Git common directory")
        with ExitStack() as custody:
            controller = controller_for_source(source)
            if controller is None:
                source_git = drv.Git(source)
                observed = source_git.checkout_observation()
                if observed.dirty_records:
                    raise DriverError(
                        "candidate runner requires clean committed controller source: "
                        f"{source}; commit the reviewed changes before adoption"
                    )
                controller = custody.enter_context(
                    controller_source(source, common_dir, observed.head)
                )
                if source_git.checkout_observation() != observed:
                    raise DriverError(
                        "candidate controller source changed during capture"
                    )
            else:
                custody.enter_context(controller_source_use(controller))
            from tools import molt_dev_controller

            # The caller may be an editable image whose site startup imports
            # its checkout even under -I. Use the controller's existing locked,
            # non-editable dependency environment while its source is retained.
            from molt.dx import RunContext

            molt_dev_controller._sync_environment(
                controller.root, environment=RunContext(repo).canonical_env(os.environ)
            )
            runner_prefix = python_command(str(controller.driver))
            runner_prefix[0] = str(venv_python(controller.root / ENVIRONMENT_NAME))
            if "-I" not in runner_prefix:
                runner_prefix.insert(1, "-I")
            if "-B" not in runner_prefix:
                runner_prefix.insert(1, "-B")
            pid = launch_detached(
                paths.runners / name,
                [
                    *runner_prefix,
                    *_runner_args(args, "run"),
                    "--repo",
                    str(repo),
                    "--candidate-controller",
                ],
                cwd=repo,
                environment=os.environ,
                controller=controller,
            )
        _ok(f"candidate runner {name!r} spawned from {controller.root}: pid {pid}")
        _ok(f"runner evidence: {paths.runners / name} (run.log/rc)")
        return
    _detach_runner(paths, repo, args, name, "run")


def _detach_runner(
    paths: QueuePaths,
    repo: Path,
    args: argparse.Namespace,
    name: str,
    command: Literal["run", "postsubmit"],
) -> None:
    drv = _driver()
    detached = drv.build_parser().parse_args(
        [
            *("detached-run", "--name", name, "--state-dir", str(paths.runners)),
            *("--cwd", str(repo), "--"),
            *python_command(str(_driver_path(drv))),
            *_runner_args(args, command),
            "--repo",
            str(repo),
        ]
    )
    drv.cmd_detached_run(detached)


def _runner_exited_without(paths: QueuePaths, request_id: str) -> Path | None:
    """The newest runner's state dir when no runner can still land the request.

    A runner holds its lock while it lands a batch and waits for it briefly
    between batches (`_take_runner_lock`), and its supervisor writes the exit
    status last (the detached-run protocol). So a free lock, no runner that may
    still land (`_runner_may_land`) and a still-queued request mean nothing will
    land it. Every runner counts, not only the newest: an older one can be
    waiting for the lock while a newer one has exited.
    """
    if not (paths.requests / f"{request_id}.json").is_file():
        return None
    if not _runner_lock_free(paths.runner_lock):
        return None
    runners = sorted(paths.runners.iterdir()) if paths.runners.is_dir() else []
    if not runners:
        return None
    newest = runners[-1]
    if any(_runner_may_land(state, newest=state == newest) for state in runners):
        return None
    if read_result(paths, request_id) is not None:
        return None
    return newest


def _runner_may_land(state: Path, *, newest: bool) -> bool:
    """Whether the runner recorded in ``state`` has not finished.

    It has not written ``rc``, and the process its ``pid`` file names is
    alive and is that runner's supervisor: its argv names the runner's own
    ``worker.json``, so a reused pid never counts. The launcher publishes
    ``pid`` once the supervisor runs; before that only the newest runner can
    still be starting. The supervisor is the launching ``land`` process's
    child, so after it dies it stays an unreaped zombie of the process that
    waits here: the probe counts a zombie dead and never reaps. A ``pid`` file
    that names no process (0, negative, beyond the OS width) proves no exit,
    so it reads as one not yet written.
    """
    if (state / "rc").is_file():
        return False
    try:
        pid = int((state / "pid").read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return newest
    if not process_model.valid_pid(pid):
        return newest
    try:
        if not process_model.pid_alive(pid):
            return False
    except OSError:
        return True  # Unknown does not establish supervisor death.
    argv = process_model.process_command_argv(pid)
    if argv is None:
        return True  # This platform does not show argv; liveness decides.
    return any(
        Path(part).name == "worker.json" and Path(part).parent.name == state.name
        for part in argv
    )


def _await_landing(paths, request_id: str) -> int:
    delay = _AWAIT_POLL_MIN_S
    while (result := read_result(paths, request_id)) is None:
        exited = _runner_exited_without(paths, request_id)
        if exited is not None:
            how = (
                "exited"
                if (exited / "rc").is_file()
                else "died before it wrote an exit status"
            )
            _fail(
                f"{request_id} is still queued, but its runner {how} "
                f"(see {exited / 'run.log'}); `molt_dev.py queue run` restarts it"
            )
            return EXIT_FAIL
        time.sleep(delay)
        delay = min(_AWAIT_POLL_MAX_S, delay * 2)
    status = LandingStatus(result["status"])
    if status is LandingStatus.LANDED:
        _ok(f"{request_id} landed in {result['landed'][:12]}")
        return EXIT_OK
    _fail(f"{request_id} {status}: {result['detail']}")
    return EXIT_FAIL


def _sandbox_git(sandbox: Path, git: Git, upstream: str) -> Git:
    """A queue-owned worktree; created once, so its build state stays warm."""
    drv = _driver()
    if not (sandbox / ".git").exists():
        sandbox.parent.mkdir(parents=True, exist_ok=True)
        git._run(["worktree", "add", "--detach", "--quiet", str(sandbox), upstream])
    if sandbox.resolve() not in git.worktree_paths():
        raise DriverError(f"{sandbox} is not a worktree of this repository")
    return drv.Git(sandbox.resolve())


def _land_one_batch(args: argparse.Namespace, git, paths) -> bool:
    """Land one batch; True transfers unfinished retirement to published main."""
    from tools.molt_dev_land_fast import FastStage

    drv = _driver()
    git.fetch(args.remote, args.branch)
    upstream = drv.require_git_object_id(
        git.rev_parse(f"{args.remote}/{args.branch}"), label="queue upstream"
    )
    ready = pending(paths)
    from tools.molt_dev_change_ids import landing_representation

    already_landed = [
        request
        for request in ready
        if landing_representation(git, request.head, upstream).landed
    ]
    if already_landed:
        if not _after_landing(git.repo, already_landed, args, paths, upstream):
            return True
    ready = pending(paths)
    order, unclassified = classify_ready(git, upstream, ready)
    for request, error in unclassified:
        record_result(paths, request, status=LandingStatus.FAILED, detail=str(error))
        _fail(f"{request.id} failed: {error}")
    ready = [request for request in ready if request.id in order]
    if not ready:
        # The same plan owner drops closed requests after a retirement repin.
        next_batch(paths, ready, order={})
        return False
    # A later request can repair a head left in a persisted split. Qualify
    # the maximal tips, keeping their ancestors pending if the tips fail.
    heads = {request.head for request in ready}
    if len(heads) > 1:
        heads = set(
            git._run(["merge-base", "--independent", *sorted(heads)]).stdout.split()
        )
    batch = next_batch(paths, [r for r in ready if r.head in heads], order=order)
    sandbox = _sandbox_git(paths.sandbox, git, upstream)

    def run_git(arguments):
        proc = sandbox._run(list(arguments), check=False)
        return GitResult(proc.returncode, proc.stdout, proc.stderr)

    _step(f"landing batch of {len(batch)} on {git.short(upstream)}")
    candidate = build_candidate(run_git, upstream, batch)
    for request, reason in candidate.conflicted:
        record_result(paths, request, status=LandingStatus.CONFLICT, detail=reason)
        _warn(f"{request.id} {reason}")
    if not candidate.included:
        retire_batch_plan(paths, batch)
        return False
    tested = tested_receipt(paths, candidate.included)
    integration = drv.build_parser().parse_args(
        [
            "integrate",
            "--repo",
            str(sandbox.repo),
            "--remote",
            args.remote,
            "--branch",
            args.branch,
            "--expected-upstream",
            upstream,
            "--wait-for-lock",
            *(
                ["--pinned-controller", args.pinned_controller]
                if args.pinned_controller
                else ["--candidate-controller"]
            ),
            *(
                ["--carry-tree", tested[0], "--carry-base", tested[1]]
                if tested is not None
                else []
            ),
        ]
    )
    try:
        drv.cmd_integrate(integration)
    except RebaseConflict as exc:
        # main moved under the batch; the next runner rebuilds it on the new tip.
        _warn(f"main moved; rebuilding the batch: {exc}")
        return False
    except PublicationUnconfirmed as exc:
        if exc.tested_tree is not None:
            record_tested(
                paths, candidate.included, tree=exc.tested_tree, base=upstream
            )
        if not isinstance(exc, PublicationRace):
            raise
        _warn(f"main moved; rebuilding the batch: {exc}")
        return False
    except CandidateFailure as exc:
        if len(candidate.included) > 1:
            _warn(f"batch of {len(candidate.included)} failed; bisecting")
            bisect(paths, batch, candidate.included)
            return False
        (request,) = candidate.included
        record_result(paths, request, status=LandingStatus.FAILED, detail=str(exc))
        # The runner's log is where an operator looks first: say why.
        _fail(f"{request.id} failed: {exc}")
        retire_batch_plan(paths, batch)
        return False
    except GateStopped as exc:
        # Preserve an infrastructure outcome for each selected request and
        # keep serving the rest of the queue.
        for request in candidate.included:
            record_result(
                paths,
                request,
                status=LandingStatus.STOPPED,
                detail=str(exc),
                stop=(FastStage.PRECHECK, exc.reason),
            )
            _fail(f"{request.id} stopped: {exc}")
        retire_batch_plan(paths, batch)
        return False
    landed = drv.require_git_object_id(sandbox.head_sha(), label="landed batch")
    # A conflict can remove the containing tip. Close only requests
    # actually represented by the published history.
    covered = [
        r for r in ready if r.head not in heads and git.is_ancestor(r.head, landed)
    ]
    if not _after_landing(
        sandbox.repo, [*candidate.included, *covered], args, paths, landed
    ):
        return True
    retire_batch_plan(paths, batch)
    return False


def _after_landing(
    sandbox: Path, requests, args: argparse.Namespace, paths, landed: str
) -> bool:
    """Refresh the shared hooks from the published main; retire landed lanes.

    Publish terminal success only after the managed lane retirement finishes.
    """
    drv = _driver()
    try:
        launch_directory = Path.cwd()
    except FileNotFoundError:
        # Retention can remove an earlier batch's launch checkout while this
        # runner is publishing. The verified sandbox is still owned by the
        # queue and can carry terminal bookkeeping and the controller repin.
        os.chdir(sandbox)
        launch_directory = sandbox
    # A candidate facade from an older launcher may still execute in a lane
    # this batch just published. Leave the exact enrolled requests pending;
    # published main can finish retirement after the runner lock is released.
    source_paths = [_COMMANDS.repo_root.resolve(), launch_directory.resolve()]
    if drv.__file__ is not None:
        source_paths.append(_driver_path(drv))
    if any(
        (request.branch or "").startswith("lane/")
        and any(
            host_path_is_within(source, Path(request.worktree).resolve())
            for source in source_paths
        )
        for request in requests
    ):
        _warn("published batch needs a surviving controller for managed retirement")
        return False
    from molt import checkout_provisioning as provisioning

    try:
        hooks = provisioning.checkout_input(
            "git-hooks", sandbox, guard_source_root=_COMMANDS.repo_root
        )
        if provisioning.declares(hooks):
            provisioning.ensure_input(hooks)
    except provisioning.ProvisioningError as exc:
        _warn(f"managed hooks not refreshed after the landing: {exc}")
    sandbox_git = _driver().Git(sandbox)
    follow_main(sandbox_git, landed, remote=args.remote, branch=args.branch)
    from tools import molt_dev_lanes, molt_dev_retire

    upstream = f"{args.remote}/{args.branch}"
    ignore_globs = tuple(_driver().DEFAULT_IGNORE_GLOBS)
    for request in requests:
        status = LandingStatus.LANDED
        detail = "published; landed branch and checkout retired"
        if not (request.branch or "").startswith("lane/"):
            kept = molt_dev_retire.retire_landed_branches(
                sandbox_git,
                upstream,
                ignore_globs,
                source=request.branch,
                sweep=False,
            )
            if kept:
                status = LandingStatus.LANDED_RETIREMENT_FAILED
                detail = f"source landed in {landed}; kept: " + "; ".join(kept)
        else:
            slug = request.branch.removeprefix("lane/")
            kept = molt_dev_lanes.retire_landed_lane(
                sandbox,
                slug=slug,
                remote=args.remote,
                branch=args.branch,
                tip=request.head,
                worktree=Path(request.worktree),
            )
            if kept is None:
                detail = "published; managed lane retirement complete"
            else:
                status = LandingStatus.LANDED_RETIREMENT_FAILED
                detail = (
                    f"source landed in {landed}; retirement failed: {kept}. "
                    f"Integration owner: reconcile custody, then run `molt_dev.py lane "
                    f"retire {slug}` from a surviving checkout; do not rerun landing gates."
                )
                _warn(detail)
        record_result(paths, request, status=status, landed=landed, detail=detail)
    molt_dev_retire.retire_landed_branches(
        sandbox_git,
        upstream,
        ignore_globs,
        source=None,
        # This batch's own sources already retired above, or said why not.
        keep=(
            f"refs/heads/{args.branch}",
            *(f"refs/heads/{request.branch}" for request in requests if request.branch),
        ),
    )
    return True


def _runner_context(args: argparse.Namespace) -> tuple[Git, QueuePaths, str]:
    """Admit the controller once. Each sandbox owns its Python environment."""
    repo = Path(args.repo).resolve()
    paths = queue_paths(repo)
    paths.root.mkdir(parents=True, exist_ok=True)
    controller = integration_controller(args)
    for key in ("MOLT_VENV", "UV_PROJECT_ENVIRONMENT", "VIRTUAL_ENV"):
        os.environ.pop(key, None)
    return _driver().Git(repo), paths, controller


def cmd_queue_run(args: argparse.Namespace) -> int:
    drv = _driver()
    git, paths, controller = _runner_context(args)
    retire_old_records(paths, now=time.time())
    upstream_ref = f"refs/remotes/{args.remote}/{args.branch}"
    while True:
        handle = _take_runner_lock(paths.runner_lock)
        if handle is None:
            _ok("another landing runner is active")
            return EXIT_OK
        needs_repin = main_changed = False
        try:
            for request_id in finish_interrupted_closes(paths):
                _ok(f"{request_id}: finished an interrupted close (its result exists)")
            if pending(paths):
                before = git._run(
                    ["rev-parse", "--verify", "--quiet", upstream_ref], check=False
                ).stdout.strip()
                _step(f"landing runner ({controller})")
                needs_repin = _land_one_batch(args, git, paths)
                main_changed = git.rev_parse(upstream_ref) != before
        finally:
            drv._release_file_lock(handle)
        if needs_repin:
            main = drv._main_worktree(git)
            if main is None:
                raise DriverError(
                    "cannot find a surviving main checkout for retirement"
                )
            # A forwarded POSIX process inherits cwd. Move both it and the
            # queue's repo coordinate outside the lane before publication can
            # release that lane; no candidate-adoption flag crosses this hop.
            os.chdir(main)
            args = argparse.Namespace(**{**vars(args), "repo": str(main)})
        elif main_changed or not pending(paths):
            # A request arriving after the release starts its own runner.
            _start_postsubmit(paths, git.repo, args)
            if not main_changed:
                _ok("landing queue is empty")
                return EXIT_OK
        elif args.pinned_controller is None:
            continue
        # A new publication can replace the driver. Never carry a candidate flag.
        return run_from_pinned_controller(args, _runner_args(args, "run"))


def _start_postsubmit(paths: QueuePaths, repo: Path, args: argparse.Namespace) -> None:
    # An active writer fetches again after release. A hold can outlive
    # its collector; only the next writer may clear it, after rechecking.
    if not _runner_lock_free(paths.postsubmit_lock) or PostsubmitHold.blocking(paths):
        return
    name = "postsubmit-" + datetime.now(UTC).strftime("%Y%m%dT%H%M%S%fZ")
    _detach_runner(paths, repo, args, name, "postsubmit")


def cmd_queue_postsubmit(args: argparse.Namespace) -> int:
    """Qualify the newest published tree in postsubmit's own sandbox."""
    drv = _driver()
    git, paths, _ = _runner_context(args)
    upstream_ref = f"refs/remotes/{args.remote}/{args.branch}"
    handle = _take_runner_lock(paths.postsubmit_lock)
    if handle is None:
        _ok("a postsubmit runner is active")
        return EXIT_OK
    before = None
    try:
        hold = PostsubmitHold.read(paths)
        if hold and not hold.resolved(paths):
            health = PostsubmitStatus.CUSTODY_BLOCKED
        else:
            if hold:
                write_exact(paths.postsubmit_hold, None)
            before = git.rev_parse(upstream_ref)
            health = _postsubmit(args, git, paths)
    finally:
        drv._release_file_lock(handle)
    # Closure can race a publication that saw our lock and skipped launch.
    if health is PostsubmitStatus.CUSTODY_BLOCKED:
        if hold := PostsubmitHold.blocking(paths):
            _warn(f"postsubmit blocked at {hold.path}: {hold.reason}; {hold.action}")
            return EXIT_FAIL
    git.fetch(args.remote, args.branch)
    newest = git.rev_parse(upstream_ref)
    if newest == before and health in (
        PostsubmitStatus.INCONCLUSIVE,
        PostsubmitStatus.CUSTODY_BLOCKED,
    ):
        return EXIT_FAIL  # Never loop on the same attempted publication.
    if health is PostsubmitStatus.GREEN and last_green(git) == newest:
        return EXIT_OK
    decisive = postsubmit_results(paths, limit=1, statuses=DECISIVE_POSTSUBMIT)
    if decisive and decisive[0]["commit"] == newest and decisive[0]["status"] == health:
        # A failed last-green projection leaves the exact verdict durable.
        return EXIT_OK if health is PostsubmitStatus.GREEN else EXIT_FAIL
    # Main moved (a landing, or the culprit's revert) or the run was cancelled.
    return run_from_pinned_controller(args, _runner_args(args, "postsubmit"))


# Ref namespaces with an owner that reads and retires them. Every other ref
# is custody debt that `queue status` counts (target zero).
_OWNED_REF_PREFIXES = (
    "refs/heads/",
    "refs/remotes/",
    "refs/tags/",
    LAST_GREEN_REF,
    LINUX_VM_NAMESPACE,
)


def custody_counts(repo: Path) -> dict[str, object]:
    """Branches, worktrees and unowned refs: one ref read, one worktree read."""
    git = _driver().Git(repo)
    listed = git._run(["for-each-ref", "--format=%(refname)"], check=False)
    if listed.returncode != 0:
        return {
            "unavailable": (listed.stderr.strip().splitlines() or ["git failed"])[0]
        }
    refs = listed.stdout.split()
    unowned: dict[str, int] = {}
    for ref in refs:
        if not ref.startswith(_OWNED_REF_PREFIXES):
            namespace = "/".join(ref.split("/")[:2])
            unowned[namespace] = unowned.get(namespace, 0) + 1
    return {
        "branches": sum(ref.startswith("refs/heads/") for ref in refs),
        "linux_vm_refs": sum(ref.startswith(LINUX_VM_NAMESPACE) for ref in refs),
        "worktrees": len(git.worktree_paths()),
        "unowned_refs": sum(unowned.values()),
        "unowned_refs_by_namespace": unowned,
    }


def _queue_stall(paths: QueuePaths, count: int, elapsed: timedelta) -> str:
    if _runner_lock_free(paths.runner_lock):
        reason = "no runner holds the batch lease"
    else:
        reason = "batch lease held"
        log = max(paths.runners.glob("runner-*/run.log"), default=None)
        if log is not None:
            with log.open("rb") as stream:
                stream.seek(max(0, stream.seek(0, 2) - 8192))
                lines = stream.read().decode(errors="replace").splitlines()
            if lines:
                reason += f" ({log.parent.name}) {lines[-1][:300]}"
    minutes = elapsed // timedelta(minutes=1)
    return f"LANDING STALLED {minutes} min, {count} pending, {reason}"


def cmd_queue_status(args: argparse.Namespace) -> int:

    if args.recent < 0:
        raise DriverError("--recent must be non-negative", code=EXIT_USAGE)
    paths = queue_paths(Path(args.repo).resolve())
    requests = pending(paths)
    plan = (
        json.loads(paths.plan.read_text(encoding="utf-8"))["groups"]
        if paths.plan.is_file()
        else []
    )
    activity = queue_activity(paths, requests, limit=args.recent)
    report = {
        "pending": [request.id for request in requests],
        "plan": plan,
        "recent": activity.recent,
        "postsubmit": postsubmit_results(paths, limit=args.recent),
        "instructions": _latest_instruction_verdict(Path(args.repo).resolve()),
        "custody": custody_counts(Path(args.repo).resolve()),
    }
    if activity.stall:
        report["stall"] = activity.stall
    if hold := PostsubmitHold.blocking(paths):
        report["postsubmit_hold"] = hold.record()
    print(json.dumps(report, indent=2, sort_keys=True))
    return EXIT_OK


def cmd_queue_withdraw(args: argparse.Namespace) -> int:
    """Close pending requests without testing them, between batches."""

    drv = _driver()
    paths = queue_paths(Path(args.repo).resolve())
    paths.root.mkdir(parents=True, exist_ok=True)
    handle = _take_runner_lock(paths.runner_lock)
    if handle is None:
        _fail(
            "a landing batch is running; withdraw after it ends "
            "(`molt_dev.py queue status` shows the batch plan)"
        )
        return EXIT_FAIL
    try:
        finish_interrupted_closes(paths)
        request_ids = list(dict.fromkeys(args.request_ids))
        queued = {request.id for request in pending(paths)}
        unknown = [item for item in request_ids if item not in queued]
        if unknown:
            raise DriverError("not pending landing requests: " + ", ".join(unknown))
        for request_id in request_ids:
            request = withdraw(paths, request_id, reason=args.reason)
            _ok(f"withdrew {request.id} ({request.branch or request.head[:12]})")
    finally:
        drv._release_file_lock(handle)
    # A `land` that probed the lock while this command held it started no
    # runner; start one for any request still queued, as `land` would.
    if pending(paths):
        main_checkout = drv._main_worktree(drv.Git(Path(args.repo).resolve()))
        if main_checkout is None:
            raise DriverError(
                "cannot find the main worktree to run the landing runner from"
            )
        _start_queue_runner(paths, main_checkout, args)
    return EXIT_OK


def add_queue_arguments(
    sub: Any,
    *,
    add_repo_arg: Callable[[argparse.ArgumentParser], None],
    add_remote_branch: Callable[[argparse.ArgumentParser], None],
) -> None:
    """The ``land`` and ``queue run|status`` subcommands."""
    # land / queue (docs/design/landing_queue.md)
    p_land = sub.add_parser(
        "land",
        help="queue this checkout's commit for the landing runner and return",
    )
    add_repo_arg(p_land)
    add_remote_branch(p_land)
    p_land.add_argument(
        "--wait",
        action="store_true",
        help="wait for landing and managed lane retirement; stop editing the enrolled lane",
    )
    p_land.add_argument(
        "--candidate-controller",
        action="store_true",
        help="run this checkout's driver and runner instead of main's pinned "
        "controller (repairs a broken controller)",
    )
    precheck = p_land.add_mutually_exclusive_group()
    precheck.add_argument(
        "--no-precheck",
        action="store_true",
        help="queue without first repairing the lane and running its precheck "
        "(the batch still runs every gate)",
    )
    precheck.add_argument(
        "--precheck-only",
        action="store_true",
        help="repair the lane, run static checks and the try run, then stop: "
        "nothing is queued and no runner starts (a worker's handoff check); "
        "a precheck the budget cut short exits 1",
    )
    precheck.add_argument(
        "--static-only",
        action="store_true",
        help="repair the lane and run its static gates (lint, format, generators, "
        "registries, policy), then stop: no try run, nothing queued",
    )
    precheck.add_argument(
        "--fast",
        action="store_true",
        help="the integrator's push: merge main into the lane, run its static gates "
        "and complete try run on the merged tree, write a landing receipt, and push "
        "one landing commit with a lease (docs/design/landing_queue.md, section 9)",
    )
    p_land.add_argument(
        "--owner-approval",
        metavar="HF-ID",
        help="land --fast with a one-use compiler approval already published on main",
    )
    p_land.add_argument(
        "--subject",
        help="land --fast: the landing commit's first line; the receipt writes the rest",
    )
    p_land.add_argument(
        "--no-push",
        action="store_true",
        help="land --fast: stop after the receipt; a later land --fast pushes it",
    )
    p_land.add_argument(
        "--keep-going",
        action="store_true",
        help="land --fast --no-push: run every selected gate and test without "
        "stopping, retrying or reusing results, then print one table of the "
        "failures; writes no receipt",
    )
    p_land.add_argument(
        "--dry-run",
        action="store_true",
        help="land --fast: print the merge and the static, try-run and deferred "
        "gates without publishing",
    )
    add_pinned_controller_arguments(p_land)
    p_land.set_defaults(func=cmd_land)

    p_queue = sub.add_parser("queue", help="the landing queue's runner and state")
    queue_sub = p_queue.add_subparsers(dest="queue_command", required=True)
    p_run = queue_sub.add_parser(
        "run", help="land queued commits in batches; `land` starts it"
    )
    add_repo_arg(p_run)
    add_remote_branch(p_run)
    p_run.add_argument(
        "--candidate-controller",
        action="store_true",
        help="run this checkout's driver instead of main's pinned controller",
    )
    add_pinned_controller_arguments(p_run)
    p_run.set_defaults(func=cmd_queue_run)
    p_postsubmit = queue_sub.add_parser(
        "postsubmit", help="qualify main's newest head; the landing runner starts it"
    )
    add_repo_arg(p_postsubmit)
    add_remote_branch(p_postsubmit)
    p_postsubmit.add_argument(
        "--candidate-controller",
        action="store_true",
        help="run this checkout's driver instead of main's pinned controller",
    )
    add_pinned_controller_arguments(p_postsubmit)
    p_postsubmit.set_defaults(func=cmd_queue_postsubmit)
    p_status = queue_sub.add_parser("status", help="pending requests and results")
    add_repo_arg(p_status)
    p_status.add_argument(
        "--recent",
        type=int,
        default=10,
        help="newest results to show (0 omits history)",
    )
    p_status.set_defaults(func=cmd_queue_status)
    p_withdraw = queue_sub.add_parser(
        "withdraw", help="close pending requests without testing them"
    )
    add_repo_arg(p_withdraw)
    add_remote_branch(p_withdraw)
    p_withdraw.add_argument(
        "--candidate-controller",
        action="store_true",
        help="run this checkout's driver instead of main's pinned controller",
    )
    add_pinned_controller_arguments(p_withdraw)
    p_withdraw.add_argument(
        "request_ids", nargs="+", metavar="REQUEST_ID", help="ids that `land` printed"
    )
    p_withdraw.add_argument(
        "--reason", required=True, help="why; the result records it as its detail"
    )
    p_withdraw.set_defaults(func=cmd_queue_withdraw)

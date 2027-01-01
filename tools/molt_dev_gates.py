"""Landing-gate execution for ``tools/molt_dev.py integrate``.

Explicit pytest nodes collect first under the same environment without executing
test bodies or replacing mandatory gates. The first observed gate failure cancels
remaining work through the existing guards. Outcomes report in declared order.
A gate's nonzero exit raises ``GateFailure``, a ``CandidateFailure``
the landing queue bisects on; a stop of the runner itself stays a plain
``DriverError``. Every gate executes through the one proof executor
(``tools/proof_executor.py``) in its plan resource class: gates that may build
with Cargo keep rule order and share products with declared readers.
Pytest sessions run beside them in the
memory slice the executor exports, and read-only checks fill the rest, all
bounded by the plan's executor ceiling and ``molt.host_capacity``
(docs/design/host_capacity.md, "One scheduler"). The block leaves a receipt
with each gate's duration and peak RSS. Every gate writes its streams to files
while it runs (`prepare_gate_streams`); the terminal shows a failure's bounded
tail.
"""

from __future__ import annotations

from tools.landing_receipt import LandingBackendCargoProfile
from tools.molt_dev_policy import (
    Deferred,
    NotRun,
    GateEnvironment,
    LandingMode,
    Prerequisite,
    PrerequisiteKind,
    SelectedGate,
    backend_prebuild_command,
)
from tools.proof_plan import CargoTargetAccess

from collections.abc import Callable, Collection, Iterable, Iterator, Mapping, Sequence
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, nullcontext
from dataclasses import dataclass, field, replace
from enum import StrEnum
import datetime as dt
import hashlib
from itertools import groupby
import json
import math
import os
from pathlib import Path
import re
import sys
import shutil
import tempfile
import threading
import time
from typing import TYPE_CHECKING, Any, Literal, Protocol, assert_never

from tools import harness_memory_guard, proof_executor, proof_receipts
from tools.driver_errors import (  # noqa: E402
    CandidateFailure,
    DriverError,
    GateFailure,
    GateStopped,
    StopReason,
)
from tools.molt_dev_common import _say, _warn  # noqa: E402
from tools.molt_dev_try_run import (
    ReportPhase,
    TryPhase,
    TryRunClock,
    ignore_phase,
)
from tools.proof_command_argv import (
    declares_worker_memory,
    pytest_timing_options,
    with_pytest_options,
)

if TYPE_CHECKING:
    from _thread import LockType
    from tools.gate_result_cache import BaseObservation

    from molt.disk_capacity import (
        BatchReservation,
        CapacityShortfall,
        DiskCapacityProbe,
    )
    from molt.host_capacity import (
        Demand,
        HostBudget,
        HostWorkClass,
        Lease,
        QueuePlace,
    )
    from molt.lease_cgroup import LeaseCgroup, WorkerCgroup
    from tools.disk_guard import ReclaimResult
    from tools.proof_plan import ProofCommand, ToolchainPolicy

# Local always gates share the repository-policy resource class with their CI
# commands; a policy without that class admits up to the executor ceiling.
GATE_RESOURCE_CLASS = "repository-policy"
# Farm gates have private targets except for ordered readers in one rule.
# The executor bounds simultaneous builds even when their targets differ.
CARGO_GATE_RESOURCE_CLASS = "compiler-build-resource"
# A Cargo gate's process tree peaks near 5.4 GiB (changed Clippy, changed crate
# tests on the 2026-11-15 batches); the plan's single CI slot stays for CI.
LOCAL_CARGO_GATE_BYTES = 8 << 30
# A shard owns a whole compiler tree. 7e3be5c2 measured 11.12 GiB with
# one worker. Apply the gate history margin (25%) and round up. Dividing
# a shared peak by worker count missed coincident peaks in 230778ff.
NATIVE_SHARD_BYTES = 14 << 30
LOCAL_CARGO_GATES = 3
PYTEST_GATE_RESOURCE_CLASS = "python-tests"
LOCAL_GATE_FAMILY = "local_integration"
# The largest always gate's process tree peaks below 1 GiB (structural_audit
# 0.69 GB, generators 0.50 GB on the 2026-10 tree): the host-capacity unit.
CONCURRENT_GATE_BYTES = 1 << 30


class CancelReason(StrEnum):
    """Why a runtime's owner stops its gates; each owner names its own."""

    UPSTREAM_ADVANCED = "landing gates cancelled after upstream advanced"
    # The lane precheck's try run reached its run budget or its wait bound
    # (`TryRunClock.ended` names which).
    PRECHECK_BUDGET = "the precheck try run reached its budget"
    # A farm run outlived its try's budget and wait bound: its controller died.
    PLACE_BOUND = "the try's place on this host reached its bound"
    # Postsubmit's farm share raised, so its local share stops.
    FARM_SHARE_STOPPED = "postsubmit's farm share stopped its local share"


class GateCancellation(DriverError):
    """The runtime's owner stopped its gates for ``reason``.

    ``unresolved`` names each cancelled gate whose guard closure stayed
    indeterminate, with the guard's diagnostic.
    """

    def __init__(self, reason: CancelReason, unresolved: tuple[str, ...] = ()) -> None:
        cleanup = "".join(
            f"\n    unresolved guard cleanup for {item}" for item in unresolved
        )
        super().__init__(reason.value + cleanup)
        self.reason = reason
        self.unresolved = unresolved


class GateDeadline(DriverError):
    """The gate timed out and its guard confirmed closure."""


class _SharedBatchHeld(Exception):
    """The admission gave a shared batch no lease on its first attempt.

    Another job holds a part of the host, is ahead in the queue, or held the
    class lock for that instant. ``serial`` is what runs instead.
    """

    def __init__(
        self,
        holder: str,
        serial: list[tuple[list[tuple[int, SelectedGate]], Demand | None]],
    ) -> None:
        super().__init__(holder)
        self.serial = serial


class GateAdmissionDeadline(DriverError):
    """The host-work slot stayed occupied until the diagnostic deadline."""


class GatesNotRun(DriverError):
    """Every gate that ran passed, and the class can never hold the others.
    It is neither a pass nor a candidate failure."""

    def __init__(self, not_run: Sequence[NotRun]) -> None:
        self.not_run = tuple(not_run)
        super().__init__(
            "\n".join(
                [
                    f"{len(self.not_run)} gate(s) not run:",
                    *(item.diagnostic() for item in self.not_run),
                ]
            )
        )


class GateHandoverFailed(GateStopped):
    """The run could not queue for its next gate. The gates before it ended
    first, so their results are final: ``passed`` and ``failed`` carry them."""

    def __init__(
        self,
        cause: OSError,
        passed: Sequence[SelectedGate],
        failed: Sequence[CandidateFailure],
    ) -> None:
        self.passed = tuple(passed)
        self.failed = _collected_failure(failed) if failed else None
        super().__init__(
            f"no queue place for the next gate: {cause}; "
            f"{len(self.passed)} finished gate(s) passed"
            + (f", {self.failed}" if self.failed else ""),
            reason=StopReason.INCOMPLETE,
        )


class GateMemoryPressure(DriverError):
    """The guard stopped a gate at its memory share, and closed its tree.

    The share is the free memory divided among the gates running at once, so
    the same gate can pass alone. The landing reruns the stopped gates alone
    once before it fails (2026-11-06: one `molt-wasm-host` needed 9.8-11.0 GB,
    above a 7.3-8.3 GB share, on main and on the batch). ``shown`` names them.
    """

    def __init__(
        self, message: str, shown: tuple[str, ...], peaks: Mapping[int, int]
    ) -> None:
        super().__init__(message)
        self.shown = shown
        self.peaks = peaks


class Progress(Protocol):
    def emit(self, event: str, **details: object) -> None: ...


@dataclass(frozen=True)
class GateOutcome:
    guard_result: harness_memory_guard.GuardedCompletedProcess[str]
    build_growth_bytes: int | None = None

    @property
    def returncode(self) -> int:
        return self.guard_result.returncode

    @property
    def stdout(self) -> str:
        return self.guard_result.stdout or ""

    @property
    def stderr(self) -> str:
        return self.guard_result.stderr or ""

    @property
    def peak_rss_bytes(self) -> int | None:
        peak = self.guard_result.peak_total or self.guard_result.peak
        return None if peak is None else peak.rss_kb * 1024


class GateVerdict(StrEnum):
    """Terminal decision for one action. Only a pass satisfies a selection."""

    PASSED = "success"
    FAILED = "failure"
    REFUSED = "refused"
    UNREACHED = "unreached"
    CANCELLED = "cancelled"
    SKIPPED = "skipped"

    @classmethod
    def decide(cls, record: Mapping[str, object]) -> GateVerdict:
        """Admit the executor's wire status and scope together, failing closed."""
        match record.get("status"), record.get("failure_scope"):
            case "skipped", _:
                return cls.SKIPPED
            case "cancelled", _:
                return cls.CANCELLED
            case "unreached", _:
                return cls.UNREACHED
            case "success", "none":
                return cls.PASSED
            case "failure", "partition":
                return cls.FAILED
            case _:
                return cls.REFUSED


def _classify_gate(
    outcome: GateOutcome,
    policies: tuple[ToolchainPolicy, ...],
    *,
    cancel_requested: bool,
    cargo_target_access: CargoTargetAccess,
    selected: SelectedGate | None = None,
) -> dict[str, Any]:
    """Project the actual guard result through the shared failure authority.

    ``cancel_requested`` is whether the executor had asked to stop the gate
    when its outcome arrived. The guard alone knows whether that request
    reached the running gate, so the request counts only with the guard's
    cancellation; a guard cancellation without a request stays inconsistent.
    A gate without Cargo target access makes no claim on the shared target:
    the guard's Cargo recovery there is not this gate's verdict (HF-605).
    """
    from tools.proof_plan import (
        _admitted_linker_helpers,
        _guard_closure_failure,
        _guarded_failure_scope,
    )

    if not isinstance(outcome, GateOutcome) or not isinstance(
        outcome.guard_result, harness_memory_guard.GuardedCompletedProcess
    ):
        raise DriverError("guard outcome unavailable or inconsistent")
    guard = outcome.guard_result
    memory = harness_memory_guard.memory_guard
    metrics = {
        "schema": "molt.local-gate-guard-outcome.v1",
        "command": list(guard.args),
        "returncode": guard.returncode,
        "child_returncode": guard.child_returncode,
        "cancelled": guard.cancelled,
        "descendants_closed": guard.descendants_closed,
        "timed_out": guard.timed_out,
        "memory_violation": harness_memory_guard.memory_violation_payload(guard),
        "guard_signal": guard.guard_signal,
        "exit_signal": (
            None
            if guard.cancelled
            or guard.timed_out
            or guard.violation
            or guard.guard_signal
            else memory.exit_signal_payload(guard.returncode)
        ),
        "infrastructure_failure": memory.infrastructure_failure_payload(
            guard.infrastructure_failure
        ),
        "termination_reports": memory.termination_reports_payload(
            guard.termination_reports
        ),
        "windows_job_cleanup": memory.windows_job_cleanup_payload(
            guard.windows_job_cleanup
        ),
        "cargo_incremental_quarantine": memory._cargo_incremental_quarantine_payload(
            guard.cargo_incremental_quarantine
        ),
        "temporary_artifacts": guard.temporary_artifacts,
    }
    verdict = (
        {**metrics, "cargo_incremental_quarantine": None}
        if cargo_target_access is CargoTargetAccess.NONE
        else metrics
    )
    helpers = _admitted_linker_helpers(policies)
    scope, reason = _guarded_failure_scope(
        verdict,
        metrics_valid=True,
        returncode=guard.returncode,
        cancel_requested=cancel_requested and guard.cancelled,
        admitted_linker_helpers=helpers,
    )
    if reason == "command failed":
        reason = f"exit {guard.returncode}"
        if selected is not None and guard.returncode == 2:
            import shlex
            from tools.check_changed_crate_tests import COMMAND, terminal_result

            # A usage error, another tool's exit 2 or a test printing JSON
            # cannot declare a stopped gate. Guard closure takes priority.
            command = selected.command
            argv = tuple(shlex.split(command)) if isinstance(command, str) else command
            if argv[: len(COMMAND)] == COMMAND:
                result = terminal_result(outcome.stdout)
                if (
                    result
                    and result.get("status") == "stopped"
                    and result.get("admission") in ("disk", "toolchain")
                ):
                    scope, reason = (
                        "global",
                        f"changed-crate {result['admission']} admission stopped",
                    )
    cancelled = reason == "executor cancellation"
    return {
        "status": (
            GateVerdict.CANCELLED
            if cancelled
            else GateVerdict.FAILED
            if scope == "global" or guard.returncode
            else GateVerdict.PASSED
        ),
        "failure_scope": scope,
        "failure_reason": reason,
        "cancellation_cleanup": (
            _guard_closure_failure(verdict, helpers) if cancelled else None
        ),
        "guard_outcome": metrics,
    }


#: A failed gate's terminal excerpt: the last lines of each stream, each cut
#: to a width, so one oversized line cannot flood the caller's context.
FAILURE_TAIL_LINES = 20
FAILURE_TAIL_WIDTH = 400
#: The first failure's own report is kept up to this many lines.
FIRST_FAILURE_LINES = 60
# pytest's summary lines and libtest's failed-test lines name each failure.
_FAILURE_NAME = re.compile(r"^(?:(?:FAILED|ERROR) \S|test \S+ \.\.\. FAILED$)")
# pytest's section header for one failure: "____ test_name ____".
_FAILURE_SECTION = re.compile(r"^_{3,} .+ _{3,}$")


def failure_summary(text: str) -> tuple[list[str], list[str]]:
    """Every line that names a failure, and the first failure's report.

    The writer keeps both whole: only passing output is cut. A 20-line tail
    lost two failures' names on 2026-12-13 because the run printed more
    after its summary.
    """
    lines = text.splitlines()
    names = [line for line in lines if _FAILURE_NAME.match(line)]
    first: list[str] = []
    for index, line in enumerate(lines):
        if _FAILURE_SECTION.match(line):
            for later in lines[index : index + FIRST_FAILURE_LINES]:
                if first and (
                    _FAILURE_SECTION.match(later) or later.startswith("=====")
                ):
                    break
                first.append(later)
            break
    return names, first


def gate_output_dir(receipt_path: Path) -> Path:
    """Reserve one private directory for this invocation's append-only logs."""
    stamp = time.strftime("%Y%m%dT%H%M%SZ", time.gmtime())
    parent = prerequisite_receipt_path(receipt_path).parent
    try:
        parent.mkdir(parents=True, exist_ok=True)
        return Path(tempfile.mkdtemp(prefix=f"{stamp}-{os.getpid()}-", dir=parent))
    except OSError as exc:
        raise DriverError(f"cannot reserve gate logs under {parent}: {exc}") from exc


def prerequisite_receipt_path(receipt_path: Path) -> Path:
    """Selection evidence follows the executor receipt, independently of logs."""
    return receipt_path.with_suffix(".d") / "prerequisites.json"


def prepare_gate_streams(
    directory: Path, ordinal: int
) -> tuple[tuple[Path, Path] | None, str | None]:
    """The files a gate writes its stdout and stderr to while it runs, or
    ``(None, error)`` when they cannot be prepared; the gate then runs with
    its streams in memory, and a failure shows them whole."""
    streams = (
        directory / f"gate-{ordinal:03d}.stdout.log",
        directory / f"gate-{ordinal:03d}.stderr.log",
    )
    try:
        directory.mkdir(parents=True, exist_ok=True)
    except OSError as exc:
        return None, f"{type(exc).__name__}: {exc}"
    return streams, None


def stream_record(
    streams: tuple[Path, Path] | None, error: str | None
) -> dict[str, str]:
    """Where a gate's streams are, for its receipt record and progress event."""
    if streams is None:
        return {"output_error": str(error)}
    return {"stdout_path": str(streams[0]), "stderr_path": str(streams[1])}


def gate_failure_report(outcome: GateOutcome, record: Mapping[str, str]) -> str:
    """What the terminal shows of a failed gate: where its full streams are
    and the bounded end of each; when they could not go to files, both
    streams whole, so the reason is never lost."""
    if "stdout_path" not in record:
        return (
            f"    gate output not kept ({record.get('output_error')}); "
            "its streams follow whole\n"
            f"--- stdout ---\n{outcome.stdout}\n--- stderr ---\n{outcome.stderr}\n"
        )

    def tail(text: str) -> list[str]:
        lines = text.rstrip("\n").splitlines()[-FAILURE_TAIL_LINES:]
        return [
            line
            if len(line) <= FAILURE_TAIL_WIDTH
            else f"{line[:FAILURE_TAIL_WIDTH]}... ({len(line)} chars)"
            for line in lines
        ]

    parts = [
        f"    full stdout: {record['stdout_path']}\n",
        f"    full stderr: {record['stderr_path']}\n",
    ]
    for name, text in (("stdout", outcome.stdout), ("stderr", outcome.stderr)):
        lines = tail(text)
        if lines:
            parts.append(f"    --- {name}, last {len(lines)} lines ---\n")
            parts.extend(f"{line}\n" for line in lines)
    return "".join(parts)


def gate_logs(gate: SelectedGate, stdout: Path) -> dict[str, Path]:
    """The pass cache carries the differential writer's rows with its log."""
    logs = {"stdout.log": stdout}
    if gate.differential:
        logs["results.jsonl"] = stdout.with_suffix(".jsonl")
    return logs


def programs_compared(gate: SelectedGate, stdout: Path) -> int | None:
    """How many programs of ``gate`` ran, or None without its whole result log."""
    from tools.compat import diff_results

    try:
        rows = diff_results.load_rows(gate_logs(gate, stdout)["results.jsonl"])
        ended = diff_results.outcomes(rows).values()
    except ValueError:
        return None
    return sum(outcome.status != "skipped" for outcome in ended)


def programs_passed_at_one_job(gate: SelectedGate, stdout: Path) -> dict[str, str]:
    """The programs of ``gate`` that failed at more jobs and passed at one
    job, with what each did. The rows hold both results; the gate's exit does not."""
    if not gate.differential:
        return {}
    from tools.compat import diff_results

    path = gate_logs(gate, stdout)["results.jsonl"]
    if not path.is_file():
        return {}
    return {
        program: outcome.first_run.passed_at_one_job()
        for program, outcome in diff_results.outcomes(
            diff_results.load_rows(path)
        ).items()
        if outcome.status == "passed" and outcome.first_run is not None
    }


def differential_workers(
    gate: SelectedGate, limit: int, *, starvation_read: bool | None = None
) -> int:
    """The compiler trees ``gate`` may run at once inside ``limit`` CPUs.

    A gate that names its jobs decides a landing, so its verdicts must not
    depend on load. It shares a host only where the item deadline can leave
    out CPU starvation (``tools/compat/admitted_clock.py``).
    ``starvation_read`` answers that for another host. None asks this one.
    """
    from tools.compat.admitted_clock import starvation_reported

    requested = gate.differential_jobs
    if requested is None:
        return max(1, limit)
    if starvation_read is None:
        starvation_read = starvation_reported()
    return max(1, min(limit, requested)) if starvation_read else 1


def gate_result_environment(
    gate: SelectedGate,
    environment: GateEnvironment,
    stdout: Path | None,
    *,
    workers: int = 1,
    deadline_s: float = math.inf,
) -> GateEnvironment:
    """``deadline_s`` is how long the gate may still run once it starts."""
    if not gate.differential:
        return environment
    if stdout is None:
        raise DriverError("differential gate requires a result log")
    from tools.compat.diff_results import RERUN_ENV, RESULTS_ENV

    path = gate_logs(gate, stdout)["results.jsonl"]
    # The harness appends from its workers. Each attempt starts empty.
    path.touch(exist_ok=False)
    from tools.nightly_sharding import SHARD_ITEM_TIMEOUTS_S

    timeout = SHARD_ITEM_TIMEOUTS_S["differential"]
    if not timeout or timeout < 0:
        raise DriverError("differential gate requires a positive item timeout")
    # Each worker owns its batch compiler and stdio backend. No detached
    # backend may outlive the batch or inherit its first guest's scratch.
    outputs = {
        RESULTS_ENV: str(path),
        "MOLT_DIFF_BATCH_COMPILE_SERVER": "1",
        "MOLT_DIFF_BACKEND_DAEMON": "0",
        "MOLT_BACKEND_DAEMON": "0",
        "MOLT_DIFF_TIMEOUT": str(timeout),
    }
    if gate.changed_differential:
        # Only this gate runs a mismatched program once more, at one job.
        outputs[RERUN_ENV] = str(deadline_s)
    if gate.native_corpus:
        outputs["MOLT_DIFF_GLOB"] = "**/*.py"
    outputs["MOLT_DIFF_MAX_JOBS"] = str(differential_workers(gate, workers))
    outputs["MOLT_DIFF_MEM_PER_JOB_GB"] = str(NATIVE_SHARD_BYTES >> 30)
    return environment.overlay(outputs)


def gate_environment(
    environment: GateEnvironment, profile: LandingBackendCargoProfile | None
) -> GateEnvironment:
    """A gate's admitted toolchain environment under its backend profile."""
    if profile is None:
        return environment
    from molt.cli.cargo_profiles import (
        BACKEND_PROFILE_ENV,
        RELEASE_BACKEND_CARGO_PROFILE_ENV,
    )

    return environment.overlay(
        {
            BACKEND_PROFILE_ENV: "release",
            RELEASE_BACKEND_CARGO_PROFILE_ENV: profile.value,
        }
    )


def backend_cargo_profile(
    gate: SelectedGate, mode: LandingMode
) -> LandingBackendCargoProfile | None:
    """The backend profile a gate builds under, or None for a gate that builds
    no backend."""
    return gate.bind_backend_profile(mode.backend_cargo_profile).backend_profile


@dataclass(frozen=True)
class GateRuntime:
    """What one landing's gates run against; integrate builds it once."""

    repo: Path
    environments: Mapping[tuple[str, ...], GateEnvironment]
    cargo_outputs: Mapping[tuple[str, ...], tuple[Path, ...]]
    capacity_requirements: Mapping[tuple[str, ...], int]
    progress: Progress
    check_source: Callable[[], None]
    source_changes: Callable[[], tuple[str, ...]]
    source_identity: Callable[[], dict[str, str]]
    policy_text: str
    executor_max_workers: int | None
    resource_limits: Mapping[str, int]
    toolchains: Mapping[str, dict[str, Any]]
    receipt_path: Path
    # This run's gate logs (`gate_output_dir`); the receipt names each file.
    output_dir: Path
    run_captured_gate: Callable[..., GateOutcome]
    observe_capacity: Callable[..., Any]
    say: Callable[[str], None]
    ok: Callable[[str], None]
    toolchain_policies: tuple[ToolchainPolicy, ...] = ()
    mode: LandingMode = LandingMode.PRESUBMIT
    observation_commit: str | None = None
    base_controller: str | None = None
    inventories: dict[tuple[str, ...], str] = field(default_factory=dict)
    # What the tests of a collection command could not collect, by command.
    uncollected: dict[tuple[str, ...], frozenset[str]] = field(default_factory=dict)
    # What each base collection left to observe, by (collection command,
    # settled nodes, reported nodes). A replay with no entry runs whole.
    open_nodes: dict[
        tuple[tuple[str, ...], tuple[str, ...], tuple[str, ...]], OpenNodes
    ] = field(default_factory=dict)
    cancelled: Callable[[], bool] = lambda: False
    # The owner's reason; required of every runtime that can be cancelled.
    cancel_reason: CancelReason | None = None
    deferred: tuple[Deferred, ...] = ()
    host_lease: Lease | None = None
    # Where the kernel holds this run's gates to ``host_lease``, and the farm
    # worker's own cgroup, which each lease is made in.
    lease_cgroup: LeaseCgroup | None = None
    worker_cgroup: WorkerCgroup | None = None
    work_class: HostWorkClass | None = None
    # The CPUs that this host's definition states for one batch of this work.
    batch_cpus: int | None = None
    observations: Mapping[SelectedGate, GateObservation] = field(default_factory=dict)
    # The least peak of each gate's recorded passes on this host. It sizes
    # nothing: it says whether a memory stop is the product's or the class's.
    passes: Mapping[SelectedGate, int] = field(default_factory=dict)
    # Recorded worker-seconds (``recorded_gate_work``).
    work: Mapping[SelectedGate, float] = field(default_factory=dict)
    try_run: TryRunClock | None = None
    # The host-queue place of a try that has more parts than this run. Its
    # owner closes it. ``arm_follows``: a base replay may run here next.
    place: QueuePlace | None = None
    arm_follows: bool = False
    # Where this run's owner learns that it waits, and for whom.
    report_phase: ReportPhase = ignore_phase
    admission_timeout: float | None = None
    # The run seconds left of a try that another host's clock bounds.
    try_run_left: Callable[[], float] | None = None
    # A presubmit run with no try-run clock holds the host's integration
    # slot; a farm run for another purpose (`FarmPurpose`) does not.
    integration: bool = True
    pytest_timing_dir: Path | None = None
    # Every gate that passed, in completion order: the typed outcome a caller
    # reads instead of matching rendered commands.
    passed: list[SelectedGate] = field(default_factory=list)
    # The stdout log of the run that passed, by shown command: after a rerun,
    # the rerun's log, never the failed first attempt's (landing receipt counts).
    passed_logs: dict[str, Path] = field(default_factory=dict)
    # Each gate's last exit code, by shown command.
    exit_codes: dict[str, int | None] = field(default_factory=dict)
    # Clean candidate failures collected so far in keep_going mode.
    failed: list[CandidateFailure] = field(default_factory=list)
    # Postsubmit only: the gates that the run's class can never hold.
    not_run: list[NotRun] = field(default_factory=list)
    # Where passes are recorded and reused by key (tools/gate_result_cache.py);
    # None runs every gate and records nothing.
    result_cache: Path | None = None
    timed_out: set[SelectedGate] = field(default_factory=set)
    # A failed heavy gate reruns its failed tests or itself alone before it
    # counts; `land --fast --keep-going` reports first attempts instead.
    retry_failures: bool = True
    products: Mapping[int, GateWorkspace] = field(default_factory=dict)
    capacity_recovery_lock: LockType = field(default_factory=threading.Lock)
    failed_capacity_roots: set[Path] = field(default_factory=set)
    recover_farm_capacity: Callable[[Mapping[str, str]], None] | None = None

    def backend_cargo_profile(
        self, gate: SelectedGate
    ) -> LandingBackendCargoProfile | None:
        return backend_cargo_profile(gate, self.mode)

    def gate_deadline_s(self) -> float:
        """How long a gate that starts now may run: its guard's bound, and what
        is left of the try that owns this run."""
        return min(
            math.inf if self.admission_timeout is None else self.admission_timeout,
            math.inf if self.try_run is None else self.try_run.run_left(),
            math.inf if self.try_run_left is None else self.try_run_left(),
        )

    def environment_for(
        self, gate: SelectedGate, profile: LandingBackendCargoProfile | None
    ) -> GateEnvironment:
        from molt.default_paths import run_workspace
        from molt.disk_capacity import GATE_BUILD_BYTES_ENV

        context = gate_environment(self.environments[gate.toolchains], profile)
        if gate.cargo_target_access is not CargoTargetAccess.NONE and run_workspace(
            context.environment
        ):
            observation = self.observations.get(gate)
            growth = gate_build_bytes(
                observation.build_growth_bytes if observation else None
            )
            context = context.overlay({GATE_BUILD_BYTES_ENV: str(growth)})
        if sys.platform == "darwin" and gate.shares_cargo_target:
            from molt.memory_guard_paths import STATE_ROOT_ENV, memory_guard_state_root

            # Bind the guard's existing artifact control root explicitly. Its
            # scratch lease then stays beside the admitted target, including
            # nested builds that take TMPDIR from the test session. Hot can
            # share an APFS pool with a live Lima reservation.
            env = context.environment
            if not env.get(STATE_ROOT_ENV, "").strip():
                context = context.overlay(
                    {STATE_ROOT_ENV: str(memory_guard_state_root(self.repo, env))}
                )
        return context


def gate_build_bytes(observed: int | None) -> int:
    """Use this host's gate history or round up the cold 1.348 GB product."""
    if observed is None:
        return 1_350_000_000
    if type(observed) is not int or observed <= 0:
        raise ValueError("invalid gate build growth")
    return observed


def cargo_product_groups(gates: Sequence[SelectedGate]) -> list[set[int]]:
    """A rule's ordered shared commands exchange a mutable target.

    Scheduler barriers alone do not transfer Cargo files. In particular the
    backend prebuild publishes its immutable host tool outside the target.
    A command in two rules binds their targets together.
    """
    by_rule: dict[str, set[int]] = {}
    groups: list[set[int]] = []
    for index, gate in enumerate(gates):
        if gate.cargo_target_access is CargoTargetAccess.NONE:
            continue
        group = {index}
        groups.append(group)
        if gate.cargo_target_access is not CargoTargetAccess.SHARED:
            continue
        for rule in gate.rules:
            previous = by_rule.get(rule)
            if previous is not None and previous is not group:
                group.update(previous)
                groups.remove(previous)
                for key, members in by_rule.items():
                    if members is previous:
                        by_rule[key] = group
            by_rule[rule] = group
    return groups


class GateWorkspace:
    """Own writes until the last reader closes or custody passes to the service."""

    def __init__(self, owner: Path, readers: set[int] | None = None):
        self.path = Path(tempfile.mkdtemp(prefix="g-", dir=owner))
        self.closed = True
        self.readers = readers or set()
        self.lock = threading.Lock()
        self.retired = False

    def __enter__(self) -> GateWorkspace:
        return self

    def finish(self, ordinal: int, closed: bool, passed: bool) -> None:
        with self.lock:
            self.closed &= closed
            if passed:
                self.readers.discard(ordinal)
            if not self.readers:
                self.retire()

    def retire(self) -> None:
        if self.closed and not self.retired:
            from molt.file_deletion import delete_path

            try:
                shutil.rmtree(self.path)
            except PermissionError:
                removed, error = delete_path(self.path, owning_root=self.path.parent)
                if not removed:
                    raise OSError(f"cannot retire {self.path}: {error}") from None
            self.retired = True

    def __exit__(
        self, kind: object, error: BaseException | None, trace: object
    ) -> None:
        if getattr(error, "owned_process", None) is None:
            self.retire()


def _slot_free(runtime: GateRuntime, owner: Path, label: str) -> None:
    try:
        free = shutil.disk_usage(owner).free
    except OSError as exc:
        runtime.say(f"    workspace capacity unavailable at {label}: {exc}")
    else:
        runtime.say(f"    workspace free bytes {label}: {free}")


def _run_gate_workspace(
    runtime: GateRuntime,
    ordinal: int | None,
    gate: SelectedGate,
    argv: str | tuple[str, ...],
    environment: GateEnvironment,
    cancelled: Callable[[], bool],
    streams: tuple[Path, Path] | None,
) -> GateOutcome:
    """End private writes at guard closure. Keep producer outputs for dependent gates."""
    from molt.default_paths import run_workspace
    from molt.dx import SCRATCH_STORAGE_ENV

    if runtime.lease_cgroup is not None:
        # Each launch gets a new leaf: the kernel's record of a stop is its own.
        environment = replace(environment, memory_cgroup=runtime.lease_cgroup.gate())
    owner = run_workspace(environment.environment)
    if owner is None:
        return runtime.run_captured_gate(
            argv, runtime.repo, environment, cancelled, streams
        )
    owner.mkdir(parents=True, exist_ok=True)
    with GateWorkspace(owner) as guard:
        work = guard.path
        temporary = str(work)
        overrides = {
            "MOLT_RUN_WORKSPACE": temporary,
            SCRATCH_STORAGE_ENV: f"disk:{temporary}",
            "TMPDIR": temporary,
            "TMP": temporary,
            "TEMP": temporary,
            "MOLT_DIFF_ROOT": str(work / "diff"),
            "MOLT_DIFF_TMPDIR": temporary,
        }
        product = runtime.products.get(ordinal) if ordinal is not None else None
        target = str((product or guard).path / "cargo")
        overrides.update(CARGO_TARGET_DIR=target, MOLT_DIFF_CARGO_TARGET_DIR=target)
        # Sample the existing workspace volume before guard cleanup. This
        # interval can include peers, and is not an allocation guarantee.
        free = None
        if gate.cargo_target_access is not CargoTargetAccess.NONE:
            try:
                free = shutil.disk_usage(work).free
            except OSError:
                pass
        try:
            outcome = runtime.run_captured_gate(
                argv, runtime.repo, environment.overlay(overrides), cancelled, streams
            )
        except BaseException as exc:
            if product is not None and getattr(exc, "owned_process", None) is not None:
                product.closed = False
            raise
        guard.closed = outcome.guard_result.descendants_closed is True
        if free is not None and guard.closed:
            try:
                growth = free - shutil.disk_usage(work).free
            except OSError:
                pass
            else:
                if growth > 0:
                    outcome = replace(outcome, build_growth_bytes=growth)
        if product is not None and ordinal is not None:
            product.finish(ordinal, guard.closed, outcome.returncode == 0)
    if gate.cargo_target_access is not CargoTargetAccess.NONE:
        _slot_free(runtime, owner, f"after gate {ordinal}")
    return outcome


def gate_runs_pytest(gate: SelectedGate, *, repo: Path) -> bool:
    """Structured cohorts and literal rule commands share the argv authority."""
    import shlex
    from tools.proof_command_argv import pytest_arguments

    argv = (
        tuple(shlex.split(gate.command))
        if isinstance(gate.command, str)
        else gate.command
    )
    return gate.pytest or pytest_arguments(argv, root=repo) is not None


def _compares(runtime: GateRuntime) -> bool:
    """Whether this run is an arm of a comparison: a red main's landing trial or
    the replay of its base. Each states every failure and runs all it can."""
    return (
        runtime.observation_commit is not None and runtime.mode is LandingMode.PRESUBMIT
    )


# pytest then runs every file that collects, and exits 1 for the others.
_PAST_COLLECTION_ERRORS = "--continue-on-collection-errors"


def _whole_collectors(
    argv: tuple[str, ...], uncollected: Collection[str]
) -> tuple[str, ...]:
    """``argv`` with each uncollected file named whole.

    pytest stops, and runs nothing, when a command names a test inside a file
    that does not collect. It goes past a file named whole."""
    kept: list[str] = []
    for word in argv:
        owner = next(
            (
                name
                for name in uncollected
                if word == name or word.startswith(f"{name}::")
            ),
            None,
        )
        if owner is None:
            kept.append(word)
        elif owner not in kept:
            kept.append(owner)
    return tuple(kept)


def _pytest_report_command(
    command: str | tuple[str, ...],
    gate: SelectedGate,
    runtime: GateRuntime,
    ordinal: int,
    log_dir: Path,
) -> str | tuple[str, ...]:
    """JUnit is pytest's own test-level failure evidence, kept with the gate's
    other logs in ``log_dir``: postsubmit names failing tests from it, and
    either mode reruns a failed test alone by its node ID
    (``_run_heavy_gates``). Postsubmit also runs the flaky-marked tests."""
    if not gate_runs_pytest(gate, repo=runtime.repo):
        return command
    match runtime.mode:
        case LandingMode.PRESUBMIT:
            extra: tuple[str, ...] = ()
        case LandingMode.POSTSUBMIT:
            extra = ("--run-flaky",)
        case _:
            assert_never(runtime.mode)
    import shlex

    argv = tuple(shlex.split(command)) if isinstance(command, str) else command
    if _compares(runtime):
        extra += (_PAST_COLLECTION_ERRORS,)
        if gate.collection_command is not None:
            argv = _whole_collectors(
                argv, runtime.uncollected.get(gate.collection_command, ())
            )
    if (selection := _open_nodes(gate, runtime)) is not None:
        # The stride is already taken. pytest reads the last value of an
        # option, and the digest names exactly the nodes that run.
        from molt.file_publication import atomic_write_bytes

        listed = json.dumps(selection.nodes).encode()
        log_dir.mkdir(parents=True, exist_ok=True)
        nodes = log_dir / f"gate-{ordinal:03d}.nodes.json"
        atomic_write_bytes(nodes, listed)
        extra += (
            f"--molt-run-nodes={nodes}",
            "--molt-replay-part=0/1",
            "--molt-replay-digest=" + hashlib.sha256(listed).hexdigest(),
        )
    elif gate.collection_command in runtime.inventories:
        extra += (
            "--molt-replay-digest=" + runtime.inventories[gate.collection_command],
        )
    timing = (
        pytest_timing_options(runtime.pytest_timing_dir)
        if runtime.pytest_timing_dir is not None
        else ()
    )
    return with_pytest_options(
        argv,
        *extra,
        *timing,
        "-o",
        "junit_family=xunit1",
        "--junitxml=" + str(junit_path(log_dir, ordinal)),
        repo=runtime.repo,
    )


def junit_path(log_dir: Path, ordinal: int) -> Path:
    return log_dir / f"gate-{ordinal:03d}.junit.xml"


def _numbered_attempt_directories(
    directory: Path,
    prefix: Literal[
        "postsubmit-rest-",
        "try-run-rest-",
        "heavy-rest-",
        "isolate-",
        "continue-",
        "attempt-",
    ],
) -> tuple[Path, ...]:
    """Existing directories with the exact numeric suffix of an owned phase."""
    return tuple(
        sorted(
            (
                path
                for path in directory.glob(prefix + "[0-9]*")
                if path.name.removeprefix(prefix).isdecimal() and path.is_dir()
            ),
            key=lambda path: int(path.name.removeprefix(prefix)),
        )
    )


def last_gate_attempt_directory(log_dir: Path, ordinal: int) -> Path:
    """The latest executor attempt that created this gate's stream evidence."""
    attempts = _numbered_attempt_directories(log_dir, "attempt-")
    return next(
        (
            path
            for path in reversed(attempts)
            if (path / f"gate-{ordinal:03d}.stdout.log").is_file()
        ),
        log_dir,
    )


def _check_cancellation(runtime: GateRuntime) -> None:
    if runtime.cancelled():
        raise _cancellation(runtime)


def _cancellation(
    runtime: GateRuntime, unresolved: tuple[str, ...] = ()
) -> GateCancellation:
    if runtime.cancel_reason is None:
        raise DriverError("gates were cancelled by an owner that named no reason")
    return GateCancellation(runtime.cancel_reason, unresolved)


def display(command: str | tuple[str, ...]) -> str:
    import shlex

    return command if isinstance(command, str) else shlex.join(command)


def gate_time_summary(gate_seconds: list[tuple[float, str]], *, top: int = 8) -> str:
    """The gates' total time and the slowest ones, so the costliest gates
    are visible on every landing."""
    total = sum(seconds for seconds, _ in gate_seconds)
    lines = [f"    gates: {len(gate_seconds)} in {total:.1f} s; slowest:"]
    ranked = sorted(gate_seconds, key=lambda item: item[0], reverse=True)[:top]
    for seconds, cmd in ranked:
        lines.append(f"      {seconds:7.1f} s  {cmd}")
    return "\n".join(lines)


def gate_details(ordinal: int, gate: SelectedGate) -> dict[str, object]:
    cmd = gate.command
    return {
        "gate_ordinal": ordinal,
        "command": (
            {"kind": "shell", "source": cmd}
            if isinstance(cmd, str)
            else {"kind": "argv", "argv": list(cmd)}
        ),
        "toolchains": list(gate.toolchains),
    }


def failure_lines(stream: Iterable[str]) -> Iterator[str]:
    """Read failure diagnostics from the evidence file without loading passing output."""
    section = False
    for raw in stream:
        line = raw.rstrip("\n")
        if _FAILURE_SECTION.match(line) or " panicked at " in line:
            section = True
        elif line.startswith(("=====", "test result:", "test ")) or not line:
            section = False
        if (
            section
            or _FAILURE_NAME.match(line)
            or line.startswith(("E   ", "error:", "assertion "))
        ):
            yield line


def gate_failure(
    rc: int | None,
    elapsed: float,
    shown: str,
    gate_seconds: list[tuple[float, str]],
    record: Mapping[str, str] | None = None,
    outcome: GateOutcome | None = None,
) -> GateFailure:
    """A selected gate exited nonzero: the candidate failed (the landing queue
    bisects on this type). A fault of the runner itself stays a DriverError.
    The failure's names and first report travel in the message, so a farm
    receipt carries them to its caller whole."""
    kept = (
        f"    full stdout: {record['stdout_path']}\n    full stderr: {record['stderr_path']}\n"
        if record and "stderr_path" in record
        else ""
    )
    summary = ""
    if outcome is not None:
        if record and "stdout_path" in record:
            reports = []
            for key in ("stdout_path", "stderr_path"):
                try:
                    with Path(record[key]).open(
                        encoding="utf-8", errors="replace"
                    ) as stream:
                        reports.extend(failure_lines(stream))
                except OSError as exc:
                    # Preserve the original exit and expose missing evidence.
                    reports.append(f"unavailable {key}: {exc}")
                    reports.extend(
                        failure_lines(
                            (
                                outcome.stdout
                                if key == "stdout_path"
                                else outcome.stderr
                            ).splitlines()
                        )
                    )
            summary = "".join(f"{line}\n" for line in reports)
        else:
            names, first = failure_summary(f"{outcome.stdout}\n{outcome.stderr}")
            summary = "".join(f"{line}\n" for line in (*names, *first))
    failure = GateFailure(
        f"gate failed (exit {rc}) after {elapsed:.1f} s: {shown}\n"
        + (summary + kept or f"child exited {rc}\n")
        + gate_time_summary(gate_seconds)
        + "\n    Integration halts before push; fix the gate and re-run."
    )
    failure.returncode = rc
    failure.shown = (shown,)
    return failure


def cell_work_demand(command: ProofCommand, repo: Path, worker_limit: int) -> Demand:
    """Project the subject's selected cell onto the same lease as a landing."""
    from tools.molt_dev_policy import SelectedGate

    gate = SelectedGate(command.argv, command.toolchains)
    unit = command.data.get("env", {}).get("MOLT_DIFF_MEM_PER_JOB_GB")
    return _gate_work_demand(
        gate,
        repo,
        worker_limit,
        shard_bytes=None if unit is None else int(float(unit) * (1 << 30)),
    )


def farm_worker_limit(cpus: int, stated: int | None = None) -> int:
    """The most CPUs that one batch asks for on a farm host with ``cpus``.

    ``stated`` is what the host's definition says (``Host.batch_cpus``).
    """
    return max(1, cpus // 2 if stated is None else min(stated, cpus))


def widest_batch(
    demands: Sequence[Demand],
    worker_limit: int,
    budget: HostBudget,
    shared: Demand | None = None,
) -> Demand:
    """A demand that covers every batch the executor can make of ``demands``.

    A try's place exists before its executor forms the batches
    (``_heavy_gate_batches``), so it states their bound on the host of
    ``budget``: the most CPUs and the most memory that one batch gets there.
    ``shared`` is what ``shared_batch`` asks for.
    """
    from molt.host_capacity import Demand

    cpus = max(1, min(worker_limit, sum(demand.cpus for demand in demands)))
    batches = [
        Demand(
            cpus,
            demand.bytes_per_cpu,
            memory_floor_bytes=demand.memory_floor_bytes,
            declared_floor_bytes=demand.declared_floor_bytes,
        )
        for demand in demands
    ]
    if shared is not None:
        batches.append(shared)
    most = max((budget.most_cpus(batch) for batch in batches), default=1)
    memory = max(
        (batch.memory_for(budget.most_cpus(batch)) for batch in batches), default=1
    )
    return Demand(
        most,
        max(1, memory // most),
        memory_floor_bytes=memory,
        declared_floor_bytes=max(
            (batch.declared_floor_bytes for batch in batches), default=0
        ),
    )


def _gate_work_demand(
    gate: SelectedGate,
    repo: Path,
    worker_limit: int,
    observation: GateObservation | None = None,
    *,
    shard_bytes: int | None = None,
    starvation_read: bool | None = None,
    class_bytes: int | None = None,
) -> Demand:
    """Use the command's own worker request inside its memory envelope.

    ``class_bytes`` is all that the job's class holds. A measured peak asks for
    no more than that: it can come from a larger grant, and only a run in the
    class shows whether the gate fits there. A declared size is not capped, and
    the demand carries it: no job starts with less.

    A Cargo tree shares one memory envelope across its jobs. A pytest session
    counts its xdist workers at their declared memory, Cargo access or not:
    the backend prebuild runs first, so its tests reuse that build. Counting
    such a session as one 8 GiB Cargo tree ran it at `-n 1` (b744c26b72,
    2026-12-10: 32 sessions, 6,824 s, measured tree peaks 0.17-1.77 GiB).
    """
    import shlex

    from molt.host_capacity import Demand
    from tools.proof_command_argv import pytest_allocation_request

    uses_cargo = gate.cargo_target_access is not CargoTargetAccess.NONE
    declared = LOCAL_CARGO_GATE_BYTES if uses_cargo else 0
    if gate.pytest_grant is not None:
        declared = max(declared, gate.pytest_grant.memory_bytes)
    floor = declared
    if observation is not None:
        measured = observation.budget_bytes
        if class_bytes is not None:
            measured = min(measured, class_bytes)
        floor = max(floor, measured)
    if gate.differential and shard_bytes is None:
        # Each job owns a whole compiler tree. The grant is the pool: no
        # compile starts without its tree's memory in it.
        shard_bytes = NATIVE_SHARD_BYTES
        worker_limit = differential_workers(
            gate, worker_limit, starvation_read=starvation_read
        )
    if shard_bytes is not None:
        return Demand(
            worker_limit,
            shard_bytes,
            minimum_cpus=1,
            memory_floor_bytes=floor,
            declared_floor_bytes=max(declared, shard_bytes),
        )
    if not gate_runs_pytest(gate, repo=repo):
        if not uses_cargo:
            return Demand(
                1,
                max(CONCURRENT_GATE_BYTES, floor),
                declared_floor_bytes=max(CONCURRENT_GATE_BYTES, declared),
            )
        cpus = (
            min(worker_limit, observation.cpus)
            if observation and observation.cpus
            else worker_limit
        )
        return Demand(
            cpus,
            floor // cpus,
            minimum_cpus=1,
            memory_floor_bytes=floor,
            declared_floor_bytes=declared,
        )
    argv = shlex.split(gate.command) if isinstance(gate.command, str) else gate.command
    _arguments, worker_memory, requested = pytest_allocation_request(argv, root=repo)
    workers = (
        worker_limit if requested is None else max(1, min(requested, worker_limit))
    )
    # A direct farm cell passes the lease to pytest via --cpu-grant. Only
    # automatic workers can shrink with live capacity, never an exact replay.
    unit = max(CONCURRENT_GATE_BYTES, worker_memory)
    return Demand(
        workers,
        unit,
        minimum_cpus=1 if requested is None and gate.pytest_grant is None else None,
        memory_floor_bytes=floor,
        declared_floor_bytes=max(declared, unit),
    )


def session_limit(limits: Mapping[str, int], gates: int) -> int:
    """How many pytest sessions of ``gates`` gates run at once."""
    return min(gates, limits.get(PYTEST_GATE_RESOURCE_CLASS, gates))


def shared_batch(
    entries: Sequence[tuple[int, SelectedGate, Demand]],
    cpus: int,
    *,
    host_bytes: int | None,
    sessions: int,
    work: Mapping[SelectedGate, float],
) -> tuple[list[tuple[int, SelectedGate]], Demand] | None:
    """A comparison with the pytest gates that can run beside it, or ``None``.

    A comparison is bound by memory and leaves CPUs idle. A pytest session
    keeps its launch width for life, so only a light one joins: at all ``cpus``
    its workers need less memory than comparison jobs would on the CPUs that
    the comparison leaves. The batch leaves one Cargo tree of the host free.
    A member states its demand and belongs to no ordered rule. ``work`` holds
    the recorded worker-seconds: no gate joins without its record, and the
    comparison must end before it would end after the members, alone
    (docs/design/landing_queue.md, "Gates that share a batch").
    ``sessions`` is how many pytest sessions run at once.
    """
    from molt.host_capacity import Demand

    if host_bytes is None or cpus < 2:
        return None
    # Plan order ascends by cost, so the last comparison is the longest.
    comparison = next((e for e in reversed(entries) if e[1].changed_differential), None)
    if comparison is None:
        return None
    ordinal, gate, alone = comparison
    compared = work.get(gate)
    if compared is None:
        return None
    half = cpus // 2
    jobs = min(half, alone.cpus)
    beside = max(jobs * alone.bytes_per_cpu, alone.memory_floor_bytes)
    members: list[tuple[int, SelectedGate]] = []
    unit, floors, batch, light = 0, [], None, 0.0
    for candidate, other, demand in entries:
        if (
            not other.pytest
            or other.rules
            or other.pytest_grant is not None
            or not declares_worker_memory(other.argv)
            or (seconds := work.get(other)) is None
        ):
            continue
        wider = max(unit, demand.bytes_per_cpu)
        held = sorted([*floors, demand.memory_floor_bytes])[-sessions:]
        together = max(cpus * wider, sum(held))
        each = (beside + together + cpus - 1) // cpus
        # All its members run at once, so all that it asks is its floor.
        joined = Demand(cpus, each, declared_floor_bytes=cpus * each)
        if (
            together >= (cpus - half) * alone.bytes_per_cpu
            or joined.memory_bytes > host_bytes - LOCAL_CARGO_GATE_BYTES
        ):
            continue
        unit, floors, batch = wider, held, joined
        light += seconds
        members.append((candidate, other))
    # Alone, the comparison can use every CPU that its jobs' memory allows.
    most = max(jobs, min(alone.cpus, host_bytes // alone.bytes_per_cpu))
    if batch is None or compared / jobs >= compared / most + light / cpus:
        return None
    # The comparison is first, so its jobs' memory is there when it starts.
    return [(ordinal, gate), *members], batch


def cargo_jobs_per_gate(cpus: int, cargo_gates: int) -> int:
    """Divide the CPU grant among concurrent Cargo writers."""
    return max(1, cpus // max(1, cargo_gates))


def concurrent_gate_limit() -> int:
    """Gates this host runs at once, from the host capacity authority."""
    from molt import host_capacity

    return host_capacity.worker_count(
        bytes_per_worker=CONCURRENT_GATE_BYTES,
        headroom_bytes=host_capacity.headroom_bytes(host_capacity.memory_capacity()),
    )


def _report_reclaim(shortfall: CapacityShortfall, result: ReclaimResult) -> None:
    _say(
        f"    {shortfall.volume} capacity cleanup: {len(result.reclaimed)} retired, "
        f"{result.free_before} -> {result.free_after} bytes free on "
        f"{shortfall.pressure_root}"
    )


def admit_selected_output_capacity(
    outputs: dict[tuple[str, ...], tuple[Path, ...]],
    environments: dict[tuple[str, ...], GateEnvironment],
    *,
    reservation: BatchReservation | None = None,
) -> dict[tuple[str, ...], int]:
    """Observe output capacity, reclaim once per short root, then recheck."""
    from molt.disk_capacity import minimum_headroom_bytes
    from tools.disk_guard import admit_build_capacity

    requirements = {}
    observed: set[tuple[tuple[Path, ...], int]] = set()
    attempted: set[Path] = set()
    for tools, paths in outputs.items():
        environment = environments[tools].environment
        required = minimum_headroom_bytes(environment)
        requirements[tools] = required
        key = (paths, required)
        if key in observed:
            continue
        receipt = admit_build_capacity(
            paths, env=environment, attempted=attempted, report=_report_reclaim
        )
        observed.add(key)
        _say(
            "    selected output capacity: "
            + json.dumps(
                {
                    **receipt.as_dict(),
                    "scope": "current Cargo-capable selected outputs",
                    "remaining_campaign_growth_bytes": reservation.bytes
                    if reservation
                    else None,
                    "reserved_bytes": reservation.bytes if reservation else 0,
                },
                sort_keys=True,
            )
        )
    if outputs and reservation is None:
        _say("    remaining campaign growth unknown; capacity is not reserved")
    return requirements


def observe_gate_capacity(
    paths: tuple[Path, ...],
    *,
    required_bytes: int,
    phase: str,
    gate: str,
    before: tuple[DiskCapacityProbe, ...] = (),
    observed: tuple[DiskCapacityProbe, ...] | None = None,
) -> tuple[DiskCapacityProbe, ...]:
    """Record interval observations; telemetry cannot change a gate verdict."""
    from molt.disk_capacity import probe_capacity

    try:
        probes = observed
        if probes is None:
            probes = tuple(
                probe_capacity(path, required_bytes=required_bytes) for path in paths
            )
        previous = {probe.requested_path: probe.free_bytes for probe in before}
        changes = {
            str(probe.requested_path): (
                probe.free_bytes - prior
                if isinstance(prior := previous.get(probe.requested_path), int)
                and isinstance(probe.free_bytes, int)
                else None
            )
            for probe in probes
        }
        _say(
            "    gate capacity: "
            + json.dumps(
                {
                    "scope": "Cargo-capable gate interval; not exclusive allocation",
                    "phase": phase,
                    "gate": gate,
                    "probes": [probe.as_dict() for probe in probes],
                    "free_bytes_delta": changes if phase == "after" else {},
                },
                sort_keys=True,
            )
        )
        return probes
    except Exception as exc:
        _warn(
            f"gate capacity observation unavailable ({phase}): {type(exc).__name__}: {exc}"
        )
        return ()


def _admit_gate_launch_capacity(
    runtime: GateRuntime,
    paths: tuple[Path, ...],
    environment: GateEnvironment,
    shown: str,
) -> tuple[DiskCapacityProbe, ...]:
    if not paths:
        return ()
    from molt.disk_capacity import DiskCapacityError, require_build_capacity
    from tools.disk_guard import admit_build_capacity

    env = environment.environment
    try:
        receipt = require_build_capacity(paths, env=env)
    except DiskCapacityError as first:
        shortfall = first.shortfall()
        if shortfall is None:
            raise
        # Only one launch can reclaim. Recheck under the lock so peers reuse
        # recovered capacity or see the same unresolved shortfall.
        with runtime.capacity_recovery_lock:
            if runtime.recover_farm_capacity is not None:
                runtime.recover_farm_capacity(env)
            receipt = admit_build_capacity(
                paths,
                env=env,
                attempted=runtime.failed_capacity_roots,
                report=_report_reclaim,
            )
            runtime.failed_capacity_roots.discard(shortfall.pressure_root)
    runtime.observe_capacity(
        paths,
        required_bytes=receipt.required_bytes,
        phase="before",
        gate=shown,
        observed=receipt.probes,
    )
    return receipt.probes


def gate_resource_class(gate: SelectedGate) -> str:
    """The plan resource class one landing gate is admitted in. A pytest
    session counts against the session limit even when its rules declare
    Cargo; `_shared_target_order` orders only shared-target work."""
    if gate.pytest:
        return PYTEST_GATE_RESOURCE_CLASS
    if "cargo" in gate.toolchains:
        return CARGO_GATE_RESOURCE_CLASS
    return GATE_RESOURCE_CLASS


def shared_cargo_target(
    ordinal: int, gate: SelectedGate, runtime: GateRuntime
) -> Path | None:
    """The Cargo target that ``gate`` shares with other gates of its run.

    ``None``: the gate owns its target (``_run_gate_workspace``).
    """
    from molt.default_paths import run_workspace

    environment = runtime.environments[gate.toolchains].environment
    if run_workspace(environment) is None:
        return Path(environment.get("CARGO_TARGET_DIR") or runtime.repo / "target")
    product = runtime.products.get(ordinal)
    return None if product is None else product.path / "cargo"


def _shared_target_order(
    commands: list[_LocalGateCommand],
    target: Callable[[int, SelectedGate], Path | None] = lambda _o, _g: Path(),
) -> list[_LocalGateCommand]:
    """Order shared-target work by its producers instead of one global chain.

    Independent rules can overlap with private farm targets. Each rule
    keeps its declared order: a later gate may consume an earlier one's build
    (``runtime-wasm-signatures`` compares the runtime its first gate builds).
    A pytest session merges rules, so it waits for every shared-target build
    ordered before it (``cost_order`` puts cheap gates first). A differential
    makes no product that another gate reads. A session waits for it only when
    both write one ``target`` (``shared_cargo_target``): a build there can
    replace a file between the other's build and its read (HF-1051). By default
    all gates write one target.
    Isolated targets retain their child-owned admission; failure cancellation still covers every gate of the block. Every pytest
    session and every `backend = true` gate waits for the backend prebuild
    (``with_backend_prebuild``), whatever its own Cargo access: they admit
    that backend.
    """
    prebuild = backend_prebuild_command()
    first = tuple(c.id for c in commands if c.gate.command == prebuild)
    ordered: list[_LocalGateCommand] = []
    builds: list[str] = []
    compared: dict[Path, list[str]] = {}
    last: dict[str, str] = {}
    for command in commands:
        if (
            (command.gate.pytest or command.gate.backend)
            and first
            and not command.gate.shares_cargo_target
        ):
            command = replace(command, dependencies=first)
        elif command.gate.shares_cargo_target:
            path = target(command.ordinal, command.gate)
            if command.gate.pytest:
                writers = [] if path is None else compared.get(path, [])
                after = (*builds, *writers)
            else:
                after = tuple(
                    dict.fromkeys(
                        last[rule] for rule in command.gate.rules if rule in last
                    )
                )
                if not command.gate.differential:
                    builds.append(command.id)
                elif path is not None:
                    compared.setdefault(path, []).append(command.id)
                for rule in command.gate.rules:
                    last[rule] = command.id
            if after:
                command = replace(command, dependencies=after)
        ordered.append(command)
    return ordered


def gate_dependency_closure(
    gates: Sequence[SelectedGate],
    required: Collection[SelectedGate],
    *,
    repo: Path,
    target: Callable[[int, SelectedGate], Path | None] = lambda _o, _g: Path(),
) -> tuple[SelectedGate, ...]:
    """Retain a selection and the same shared-target producers as the executor."""
    commands = _shared_target_order(
        [
            _local_command(ordinal, gate, "", repo=repo)
            for ordinal, gate in enumerate(gates, start=1)
        ],
        target,
    )
    needed = {command.id for command in commands if command.gate in required}
    for command in reversed(commands):
        if command.id in needed:
            needed.update(command.dependencies)
    return tuple(command.gate for command in commands if command.id in needed)


def _consumed_builds(
    gates: Sequence[tuple[int, SelectedGate]], *, repo: Path
) -> frozenset[SelectedGate]:
    """The backend prebuild, if a later gate of ``gates`` reads its build.

    It is the only build whose readers are declared. The order of a rule's gates
    and the order on a shared target are orders between writers.
    """
    commands = [_local_command(ordinal, gate, "", repo=repo) for ordinal, gate in gates]
    read = {
        build
        for command in _shared_target_order(commands)
        for build in command.dependencies
    }
    prebuild = backend_prebuild_command()
    return frozenset(
        command.gate
        for command in commands
        if command.id in read and command.gate.command == prebuild
    )


def _takes_integration_slot(runtime: GateRuntime) -> bool:
    """Whether one batch holds the host's integration slot and no share."""
    return (
        runtime.mode is LandingMode.PRESUBMIT
        and runtime.try_run is None
        and runtime.integration
    )


def _heavy_gate_batches(
    heavy: list[tuple[int, SelectedGate]],
    runtime: GateRuntime,
    host_limit: Callable[[], int],
    class_bytes: int | None = None,
    *,
    collect: bool = False,
) -> Iterator[tuple[list[tuple[int, SelectedGate]], Demand | None]]:
    """The batches of ``heavy`` in order, each with what it asks of the host.

    ``collect`` says that a failed gate stops no other. Only then may gates of
    different demands share a batch: a failure would cancel its peers. The
    host's definition must state the CPUs of one batch for this work: a shared
    batch asks for exactly that many.
    """
    if not heavy:
        return
    if _takes_integration_slot(runtime):
        yield heavy, None
        return

    from molt.host_capacity import HostBudget, cpu_count

    worker_limit = (
        host_limit()
        if runtime.try_run
        else farm_worker_limit(cpu_count(), runtime.batch_cpus)
    )
    entries = [
        (
            ordinal,
            gate,
            _gate_work_demand(
                gate,
                runtime.repo,
                worker_limit,
                runtime.observations.get(gate),
                class_bytes=class_bytes,
            ),
        )
        for ordinal, gate in heavy
    ]
    shared = None
    if collect and runtime.batch_cpus is not None:
        shared = shared_batch(
            entries,
            worker_limit,
            host_bytes=HostBudget.observe().memory_bytes,
            sessions=session_limit(runtime.resource_limits, len(entries)),
            work=runtime.work,
        )
    if shared is None:
        yield from _alike_batches(entries, runtime, worker_limit)
        return
    joined = {ordinal for ordinal, _gate in shared[0]}
    # Where its last gate stands: a session never passes a build before it.
    last = max(i for i, entry in enumerate(entries) if entry[0] in joined)
    before = [entry for entry in entries[:last] if entry[0] not in joined]
    yield from _alike_batches(before, runtime, worker_limit)
    yield shared
    yield from _alike_batches(entries[last + 1 :], runtime, worker_limit)


def _alike_batches(
    demands: Sequence[tuple[int, SelectedGate, Demand]],
    runtime: GateRuntime,
    worker_limit: int,
) -> Iterator[tuple[list[tuple[int, SelectedGate]], Demand | None]]:
    """One batch for each run of neighbours that ask for the same shape."""
    from molt.host_capacity import Demand

    for (memory, floor, _differential, replay), same_memory in groupby(
        demands,
        key=lambda entry: (
            entry[2].bytes_per_cpu,
            entry[2].memory_floor_bytes,
            entry[1].differential,
            # The candidate already paid for this many workers. An exact
            # replay owns its grant, never a fraction left by another arm.
            entry[0] if entry[1].pytest_grant is not None else None,
        ),
    ):
        group = list(same_memory)
        if replay is not None:
            ordinal, gate, demand = group[0]
            if runtime.base_controller is None or not gate_runs_pytest(
                gate, repo=runtime.repo
            ):
                raise DriverError("a pytest grant requires a base pytest replay")
            grant = gate.pytest_grant
            assert grant is not None
            if demand.cpus != max(1, grant.workers) or floor > grant.memory_bytes:
                raise DriverError("candidate pytest grant cannot fit this replay")
            yield (
                [(ordinal, gate)],
                demand,
            )
            continue
        yield (
            [(ordinal, gate) for ordinal, gate, _demand in group],
            Demand(
                cpus=min(worker_limit, sum(demand.cpus for _, _, demand in group)),
                bytes_per_cpu=memory,
                memory_floor_bytes=floor,
                minimum_cpus=1,
                declared_floor_bytes=max(
                    demand.declared_floor_bytes for _, _, demand in group
                ),
            ),
        )


# A gate's identity across landings: its argv without commit ids, which
# change with every base.
_COMMIT_ID = re.compile(r"\b[0-9a-f]{40}\b")
# How many of the newest heavy-block receipts give expected gate seconds
# (50 read in 22 ms warm on 2026-12-06; 200 took 0.33 s warm, 6.3 s cold).
GATE_COST_RECEIPTS = 50


def gate_cost_key(argv: Sequence[str]) -> str:
    return _COMMIT_ID.sub("{commit}", "\0".join(argv))


@dataclass(frozen=True, slots=True)
class GateObservation:
    # The most one independent job held: the whole tree's peak, except for a
    # differential, whose history divides it by the jobs that shared it.
    peak_bytes: int
    cpus: int | None
    build_growth_bytes: int | None = None

    def __post_init__(self) -> None:
        if type(self.peak_bytes) is not int or self.peak_bytes < 1:
            raise ValueError("gate RSS observation must be a positive byte count")
        if self.cpus is not None and (type(self.cpus) is not int or self.cpus < 1):
            raise ValueError("gate CPU demand must be positive")

    @property
    def budget_bytes(self) -> int:
        # Give sampled process-tree peaks 25% headroom, as for the measured
        # worker units in the plan. The guard enforces the resulting slice.
        return (5 * self.peak_bytes + 3) // 4


@dataclass(frozen=True, slots=True)
class GateHistory:
    seconds: dict[str, float]
    resources: dict[tuple[str, LandingBackendCargoProfile | None], GateObservation]


def _newest_receipts(candidates: Iterable[Path]) -> list[Path]:
    def modified(path: Path) -> float:
        try:
            return path.stat().st_mtime
        except OSError:
            return 0.0  # Retired since the listing: it hides no other receipt.

    return sorted(candidates, key=modified, reverse=True)[:GATE_COST_RECEIPTS]


def _receipt_commands(path: Path) -> list[dict[str, Any]]:
    """The commands of a receipt. One being written or retired has none."""
    try:
        return json.loads(path.read_text(encoding="utf-8")).get("commands", [])
    except (OSError, ValueError):
        return []


def recorded_gate_work(
    gates: Sequence[SelectedGate], batches: Iterable[Path], *, repo: Path
) -> dict[SelectedGate, float]:
    """The worker-seconds of each gate in its newest recorded pass.

    A comparison names other programs in each landing. Its work is the newest
    passing comparison's job-seconds for one program, times its programs. Only
    a run with a comparison reads this (``shared_batch``).

    ``batches`` are the receipts of the batches after a run's first, each one
    directory below the run's own receipt. A run of one gate has none, so it
    takes no place among the newest runs.
    """
    if not any(gate.changed_differential for gate in gates):
        return {}
    recorded: dict[str, float] = {}
    program: float | None = None
    runs: dict[Path, list[Path]] = {}
    for path in batches:
        runs.setdefault(path.parent.parent / path.name, []).append(path)
    for run in _newest_receipts(runs):
        for part in (run, *runs[run]):
            for record in _receipt_commands(part):
                argv = record.get("argv")
                if not argv or record.get("status") != GateVerdict.PASSED:
                    continue
                if programs := record.get("compared_programs"):
                    wall = record.get("duration_seconds")
                    if program is None and wall:
                        program = wall * record["differential_jobs"] / programs
                elif seconds := record.get("child_cpu_seconds"):
                    recorded.setdefault(gate_cost_key(argv), float(seconds))
    work: dict[SelectedGate, float] = {}
    for gate in gates:
        if gate.changed_differential:
            seconds = program and program * len(gate.differential_programs)
        else:
            key = gate_cost_key(_local_command(0, gate, "", repo=repo).argv)
            seconds = recorded.get(key)
        if seconds:
            work[gate] = seconds
    return work


def recorded_gate_history(
    candidates: Iterable[Path], *, commit: str = ""
) -> GateHistory:
    """Keep passing durations and measured demand, including closed failed builds."""
    seconds: dict[str, float] = {}
    resources: dict[tuple[str, LandingBackendCargoProfile | None], GateObservation] = {}
    for path in _newest_receipts(candidates):
        for record in _receipt_commands(path):
            if not record.get("argv"):
                continue
            key = gate_cost_key(record["argv"])
            # Timing history is advisory and never admits a pass, so a
            # passing status alone orders it.
            try:
                outcome = GateVerdict(record.get("status"))
            except ValueError:
                continue
            if outcome is GateVerdict.PASSED:
                seconds.setdefault(key, float(record.get("duration_seconds") or 0.0))
            elif not (
                outcome is GateVerdict.FAILED
                and (record.get("guard_outcome") or {}).get("descendants_closed")
                is True
                # Only a command that ended by itself measures its demand.
                # A killed run has global scope, and a deadline stop keeps
                # the command's own scope: both measure a fault. On
                # 2026-12-23 a nested guard killed one runaway program at
                # 75.5 GB (return code 137, no violation record on the gate):
                # its command then asked 94.4 GB on a host that can free 91
                # and held the head of the queue for 16 minutes. Such a run's
                # partial disk growth is dropped with it.
                and record.get("failure_scope") == "partition"
                and (record.get("guard_outcome") or {}).get("timed_out") is not True
                and type(record.get("build_growth_bytes")) is int
                and record["build_growth_bytes"] > 0
            ):
                continue
            peak = record.get("peak_rss_bytes")
            if type(peak) is not int or peak <= 0:
                continue
            # A later run may have fewer jobs, so the floor is one job's part.
            # Every other command, and an older receipt, has one tree.
            jobs = record.get("differential_jobs")
            if type(jobs) is int and jobs > 1:
                peak = math.ceil(peak / jobs)
            try:
                profile = record.get("backend_cargo_profile")
                profile = (
                    None if profile is None else LandingBackendCargoProfile(profile)
                )
            except ValueError:
                continue
            # A child CPU second is one core for one second. Keep the highest
            # observed utilization across the same bounded history as peak RSS.
            # A selector's base and candidate determine the changed packages.
            # Normalize commits for timing only. Never borrow another diff's growth.
            key = "\0".join(record["argv"])
            previous = resources.get((key, profile))
            cpu = record.get("child_cpu_seconds")
            wall = record.get("duration_seconds")
            cpus = previous.cpus if previous else None
            if (
                isinstance(cpu, (float, int))
                and isinstance(wall, (float, int))
                and cpu > 0
                and wall > 0
                and math.isfinite(cpu / wall)
            ):
                cpus = max(cpus or 1, math.ceil(cpu / wall))
            growth = record.get("build_growth_bytes")
            if _COMMIT_ID.search(key) and commit not in path.parts:
                growth = None
            prior = previous.build_growth_bytes if previous else None
            resources[key, profile] = GateObservation(
                max(peak, previous.peak_bytes) if previous else peak,
                cpus,
                max(prior or 0, growth)
                if type(growth) is int and growth > 0
                else prior,
            )
    return GateHistory(seconds, resources)


def gate_resource_key(
    gate: SelectedGate, *, repo: Path, mode: LandingMode
) -> tuple[str, LandingBackendCargoProfile | None]:
    """What a receipt must share with ``gate`` to measure the same work."""
    argv = _local_command(0, gate, "", repo=repo).argv
    return "\0".join(argv), backend_cargo_profile(gate, mode)


def passed_peaks(
    gates: Sequence[SelectedGate],
    receipts: Iterable[Path],
    *,
    repo: Path,
    mode: LandingMode,
) -> dict[SelectedGate, int]:
    """The least whole-tree peak of each gate's passes in one host's receipts.

    It reads every receipt that is kept, the later batches of a run included:
    a pass must not be forgotten while the gate that lost it is still stopped.
    A gate is its declared command: what one run adds to record its inputs is no
    part of it."""
    from tools.test_dependency_graph import without_observation

    least: dict[tuple[str, str | None], int] = {}
    for path in receipts:
        try:
            commands = json.loads(path.read_text(encoding="utf-8")).get("commands", ())
        except (OSError, ValueError) as exc:
            # Being written or retired. A lost pass can turn red to unproven.
            _say(f"    pass history: cannot read {path}: {exc}")
            continue
        for record in commands:
            peak = record.get("peak_rss_bytes")
            if (
                record.get("status") == GateVerdict.PASSED.value
                and record.get("argv")
                and type(peak) is int
                and peak > 0
            ):
                argv = without_observation(record["argv"])
                key = "\0".join(argv), record.get("backend_cargo_profile")
                least[key] = min(peak, least.get(key, peak))
    found = {}
    for gate in gates:
        ran, profile = gate_resource_key(gate, repo=repo, mode=mode)
        declared = "\0".join(without_observation(ran.split("\0")))
        peak = least.get((declared, None if profile is None else profile.value))
        if peak is not None:
            found[gate] = peak
    return found


def cost_order(
    gates: list[tuple[int, SelectedGate]], expected: Callable[[SelectedGate], float]
) -> list[tuple[int, SelectedGate]]:
    """Ascending expected seconds, so a cheap failure stops the landing before
    expensive gates start; each rule keeps its declared order, because a later
    gate may consume an earlier one's build (``_shared_target_order``)."""
    import heapq

    after: list[int] = [0] * len(gates)
    successors: list[list[int]] = [[] for _ in gates]
    last: dict[str, int] = {}
    for index, (_ordinal, gate) in enumerate(gates):
        for before in {last[rule] for rule in gate.rules if rule in last}:
            after[index] += 1
            successors[before].append(index)
        for rule in gate.rules:
            last[rule] = index
    cost = [expected(gate) for _ordinal, gate in gates]
    ready = [(cost[index], index) for index in range(len(gates)) if not after[index]]
    heapq.heapify(ready)
    ordered: list[tuple[int, SelectedGate]] = []
    while ready:
        _cost, index = heapq.heappop(ready)
        ordered.append(gates[index])
        for successor in successors[index]:
            after[successor] -= 1
            if not after[successor]:
                heapq.heappush(ready, (cost[successor], successor))
    return ordered


def _programs_memory_peak(
    gate: SelectedGate, record: Mapping[str, Any], runtime: GateRuntime
) -> int | None:
    """The peak of a post-submit differential whose own guard made every
    failure: that guard's limit is a part of the gate's grant, so the stop is
    the grant's and not the programs' (HF-1455).

    Every backend row of a failed program that is no pass must be the guard's
    typed stop. A program's one ``reason`` cannot say that: a memory stop on
    WASM hides a wrong answer on native. ``resource_failure`` alone cannot
    either: it also matches lines that the program printed."""
    from tools.compat import diff_results

    peak = record.get("peak_rss_bytes")
    if (
        runtime.mode is not LandingMode.POSTSUBMIT
        or not gate.differential
        or record.get("status") is not GateVerdict.FAILED
        or type(peak) is not int
        or "stdout_path" not in record
    ):
        return None
    rows = gate_logs(gate, Path(record["stdout_path"]))["results.jsonl"]
    try:
        results = diff_results.load_rows(rows)
        outcomes = diff_results.outcomes(results)
    except (OSError, ValueError):
        return None
    failed = {
        program
        for program, item in outcomes.items()
        if item.status not in ("passed", "skipped")
    }
    stops = [
        row
        for row in results
        if row["record_type"] == "backend"
        and row["file"] in failed
        and row.get("raw_status") != "pass"
    ]
    if not failed or {row["file"] for row in stops} != failed:
        return None
    guard_stopped = all(
        row.get("resource_failure") == "rss_limit_exceeded"
        and row.get("rss_limit_exceeded") is True
        for row in stops
    )
    return peak if guard_stopped else None


def _closed_memory_peak(
    outcome: GateOutcome,
    record: Mapping[str, object],
    gate: SelectedGate,
    runtime: GateRuntime,
) -> int | None:
    """Only an owned RSS stop with otherwise clean custody can be replayed."""
    from tools.proof_plan import _admitted_linker_helpers, _guard_closure_failure

    guard = outcome.guard_result
    violation = guard.violation
    evidence = record.get("guard_outcome")
    if (
        violation is None
        or violation.scope not in ("process", "process_tree")
        or violation.rss_kb <= 0
        or guard.returncode != harness_memory_guard.memory_guard.GUARD_RETURN_CODE
        or guard.cancelled
        or guard.timed_out
        or any(guard.dropped_output_bytes or ())
        or not isinstance(evidence, Mapping)
        or evidence.get("memory_violation") is None
    ):
        return None
    # Memory pressure itself is a closure refusal. Check the remaining
    # obligations independently before attributing that pressure to a gate.
    custody = {**evidence, "memory_violation": None}
    if gate.cargo_target_access is CargoTargetAccess.NONE:
        custody["cargo_incremental_quarantine"] = None
    if _guard_closure_failure(
        custody, _admitted_linker_helpers(runtime.toolchain_policies)
    ):
        return None
    return max(violation.rss_kb * 1024, outcome.peak_rss_bytes or 0)


def _observe_attempt(
    runtime: GateRuntime,
    gate: SelectedGate,
    ordinal: int,
    directory: Path,
    outcome: GateOutcome,
    classified: Mapping[str, object],
    *,
    pytest_workers: int | None = None,
    memory_bytes: int | None = None,
) -> None:
    if runtime.observation_commit is None:
        return
    verdict = GateVerdict.decide(classified)
    guard = outcome.guard_result
    if verdict not in (GateVerdict.PASSED, GateVerdict.FAILED) or (
        runtime.mode is LandingMode.POSTSUBMIT and verdict is GateVerdict.PASSED
    ):
        return
    from tools.landing_verdicts import Unobserved, record_unit, record_unobserved
    from tools.molt_dev_policy import PytestGrant

    if not guard.descendants_closed or any(guard.dropped_output_bytes or ()):
        record_unobserved(
            gate, ordinal, directory, runtime.observation_commit, Unobserved.OPEN
        )
        return
    selection = _open_nodes(gate, runtime)
    unobserved = record_unit(
        gate,
        ordinal,
        directory,
        repo=runtime.repo,
        output=runtime.output_dir,
        commit=runtime.observation_commit,
        mode=runtime.mode,
        base_replay=runtime.base_controller is not None,
        pytest_grant=PytestGrant(pytest_workers, memory_bytes)
        if pytest_workers is not None and memory_bytes is not None
        else None,
        passed=verdict is GateVerdict.PASSED,
        returncode=outcome.returncode,
        pytest=gate_runs_pytest(gate, repo=runtime.repo),
        settled=() if selection is None else selection.settled,
    )
    if unobserved is not None:
        record_unobserved(
            gate, ordinal, directory, runtime.observation_commit, unobserved
        )
        return
    if slot := _base_observation(gate, ordinal, runtime):
        path = directory / f"gate-{ordinal:03d}.failure-units.json"
        if path.is_file():
            runtime.check_source()
            stdout = directory / f"gate-{ordinal:03d}.stdout.log"
            slot.store(
                runtime.source_identity(),
                {
                    **gate_logs(gate, stdout),
                    "stderr.log": directory / f"gate-{ordinal:03d}.stderr.log",
                    "junit.xml": junit_path(directory, ordinal),
                },
                json.loads(path.read_bytes()),
            )


def run_selected_gates(
    gates: Sequence[SelectedGate],
    runtime: GateRuntime,
    gate_seconds: list[tuple[float, str]],
    *,
    host_limit: Callable[[], int] = concurrent_gate_limit,
    keep_going: bool = False,
    ordinals: Sequence[int] | None = None,
) -> None:
    """Run read-only checks first, then admit and execute heavy gates.

    The read-only checks run as before: the leading always gates as one
    executor block, then each rule check in declared order. A failing check
    therefore stops every build before it starts. The heavy gates (Cargo and
    pytest) use one integration block or, for development (try run and
    postsubmit), share a grant per consecutive group with equal memory demand.
    Shared-target writers keep their declared rule order. Independent
    pytest sessions can run beside them within their memory slices.
    Heavy gates start in ascending expected seconds (``cost_order``, read
    from the evidence store's receipts; an unseen gate counts as 0 s).
    The first observed failure within a phase halts the landing: no gate
    starts after it, every running gate is cancelled through its guard (a
    landing that failed needs none of their results), and the log names the
    gates that did not pass.

    ``keep_going`` (postsubmit) runs every gate and raises one CandidateFailure
    naming each failed gate at the end: postsubmit reports main's state, and a
    first-failure stop hid every later gate (HF-937: no run since 2026-11-01
    reached a Cargo gate past its first red static check). The always block
    then lets every gate finish (``collect``), so its receipt still records
    each one for ``tools/gate_yield.py``; the other read-only checks run one at
    a time. Each batch reruns gates that a failure cancelled. Runner, custody
    and cancellation faults still stop at once. A cancelled run
    never converts partial failures into a verdict on main.
    """
    from molt.default_paths import run_workspace

    runtime.report_phase(TryPhase.RUNNING, "")
    if keep_going:
        runtime = replace(
            runtime, observation_commit=runtime.source_identity().get("commit")
        )
    owners = {
        run_workspace(runtime.environments[gate.toolchains].environment)
        for gate in gates
    }
    if len(owners) > 1:
        raise DriverError("inconsistent workspaces in gate selection")
    owner = next(iter(owners), None)
    try:
        with ExitStack() as stack:
            if owner is not None:
                owner.mkdir(parents=True, exist_ok=True)
                _slot_free(runtime, owner, "start")
                stack.callback(_slot_free, runtime, owner, "end")
                numbers = range(1, len(gates) + 1) if ordinals is None else ordinals
                products: dict[int, GateWorkspace] = {}
                for group in cargo_product_groups(gates):
                    if len(group) > 1:
                        readers = {numbers[index] for index in group}
                        product = stack.enter_context(GateWorkspace(owner, readers))
                        products.update(dict.fromkeys(readers, product))
                runtime = replace(runtime, products=products)
            _run_selected_phases(
                gates, runtime, gate_seconds, host_limit, keep_going, ordinals
            )
    except (DriverError, OSError, ValueError) as stop:
        if runtime.mode is LandingMode.POSTSUBMIT and runtime.try_run is None:
            # Only completed execution discharges an obligation. Collection
            # alone never does, even for the gate that stopped the executor.
            failed = set(stop.shown) if isinstance(stop, CandidateFailure) else set()
            reason = (
                stop.reason.value if isinstance(stop, GateCancellation) else str(stop)
            )
            need = Prerequisite(PrerequisiteKind.EXECUTION_CELL, reason)
            unfit = {
                item.gate: Prerequisite(PrerequisiteKind.HOST_CLASS, item.diagnostic())
                for item in runtime.not_run
            }
            pending = [
                Deferred(gate, (unfit.get(gate, need),), None)
                for gate in gates
                if gate not in runtime.passed and display(gate.command) not in failed
            ]
            if pending:
                _write_gate_prerequisites(gates, runtime, (*runtime.deferred, *pending))
        raise


def _collected_failure(failures: Sequence[CandidateFailure]) -> CandidateFailure:
    """One CandidateFailure naming every failed gate of ``failures``."""
    shown = tuple(dict.fromkeys(name for each in failures for name in each.shown))
    lines = []
    for each in failures:
        # A collected block's failure names its other failed gates.
        lines.append(str(each))
        lines.extend(f"gate failed: {name}" for name in each.shown[1:])
    failure = CandidateFailure(f"{len(shown)} gate(s) failed:\n" + "\n".join(lines))
    failure.shown = shown
    return failure


def _write_gate_prerequisites(
    gates: Sequence[SelectedGate], runtime: GateRuntime, deferred: Sequence[Deferred]
) -> None:
    blocked = {item.command for item in deferred}
    from molt.file_publication import atomic_write_bytes

    prerequisites = (
        json.dumps(
            {
                "schema": "molt.landing-prerequisites.v1",
                "mode": runtime.mode.value,
                "runnable": [gate.command for gate in gates if gate not in blocked],
                "deferred": [item.record() for item in deferred],
            },
            indent=2,
        )
        + "\n"
    ).encode("utf-8")
    try:
        atomic_write_bytes(
            prerequisite_receipt_path(runtime.receipt_path), prerequisites
        )
    except OSError as exc:
        raise DriverError(f"cannot retain prerequisite evidence: {exc}") from exc


def _collect_tests(
    ordinal: int,
    gate: SelectedGate,
    runtime: GateRuntime,
    gate_seconds: list[tuple[float, str]],
    options: tuple[str, ...] = (),
) -> None:
    """Collect ``gate`` before it runs. Raise when the gate cannot run.

    An arm of a comparison goes past a file that does not collect. The gate
    then runs its other files, and its own report states that file as a
    failure. ``runtime.uncollected`` tells the run which files those are.
    """
    command = gate.collection_command
    assert command is not None
    if not _compares(runtime):
        _run_serial_gate(ordinal, gate, runtime, gate_seconds, collection="collection")
        return
    from molt.pytest_junit import PytestOutcome, junit_results

    known: frozenset[str] = frozenset()
    for directory in ("collection", "collection-whole-files"):
        report = junit_path(runtime.output_dir / directory, ordinal)
        collect = with_pytest_options(
            _whole_collectors(command, known),
            *options,
            _PAST_COLLECTION_ERRORS,
            "-o",
            "junit_family=xunit1",
            f"--junitxml={report}",
            repo=runtime.repo,
        )
        try:
            _run_serial_gate(
                ordinal,
                replace(gate, collection_command=collect),
                runtime,
                gate_seconds,
                collection=directory,
            )
            return
        except GateFailure as failure:
            try:
                results = junit_results(report, allow_uncollected=True)
            except ValueError:
                results = {}
            found = known | {
                name
                for name, result in results.items()
                if result.outcome is PytestOutcome.UNCOLLECTED
            }
            if not found or not failure.clean_closure:
                raise
            # 1: every other file collected. 4: the command names a test
            # inside such a file, so it must name the file whole.
            if failure.returncode == 1:
                runtime.uncollected[command] = found
                runtime.say(
                    "    did not collect, so its other files run: "
                    + ", ".join(sorted(found))
                )
                return
            if failure.returncode != 4 or known:
                raise
            known = found


def _run_selected_phases(
    gates: Sequence[SelectedGate],
    runtime: GateRuntime,
    gate_seconds: list[tuple[float, str]],
    host_limit: Callable[[], int],
    keep_going: bool,
    ordinals: Sequence[int] | None,
) -> None:
    for item in runtime.deferred:
        runtime.say(item.diagnostic())
    _write_gate_prerequisites(gates, runtime, runtime.deferred)
    ordered = (
        list(enumerate(gates, start=1))
        if ordinals is None
        else list(zip(ordinals, gates, strict=True))
    )
    failures = runtime.failed
    # Every stride of a base command must see the same full collection.
    # Collect its inventory once per try, before looking up any cached units.
    collections = []
    for ordinal, gate in ordered:
        command = gate.collection_command
        if not command:
            continue
        if runtime.base_controller is None or not any(
            arg.startswith("--molt-replay-part=") for arg in gate.argv
        ):
            collections.append((ordinal, gate))
            continue
        if command in runtime.inventories:
            continue
        inventory = runtime.output_dir / f"gate-{ordinal:03d}.inventory"
        options: tuple[str, ...] = (f"--molt-replay-inventory={inventory}",)
        still_open = runtime.output_dir / f"gate-{ordinal:03d}.open.json"
        if gate.settled:
            from molt.file_publication import atomic_write_bytes

            settled = runtime.output_dir / f"gate-{ordinal:03d}.settled.json"
            atomic_write_bytes(settled, json.dumps(gate.settled).encode())
            options += (
                f"--molt-settled-nodes={settled}",
                f"--molt-replay-open={still_open}",
            )
        _collect_tests(ordinal, gate, runtime, gate_seconds, options)
        digest = inventory.read_text(encoding="ascii") if inventory.is_file() else ""
        if not re.fullmatch("[0-9a-f]{64}", digest):
            raise DriverError("incomplete base collection")
        runtime.inventories[command] = digest
        if gate.settled and (
            selection := OpenNodes.read(
                gate, json.loads(still_open.read_text(encoding="utf-8"))
            )
        ):
            runtime.open_nodes[command, gate.settled, gate.known] = replace(
                selection, uncollected=command in runtime.uncollected
            )
    if collections:
        _check_cancellation(runtime)
        workers = min(len(collections), host_limit())
        with ThreadPoolExecutor(max_workers=workers) as executor:
            pending = [
                executor.submit(_collect_tests, ordinal, gate, runtime, gate_seconds)
                for ordinal, gate in collections
            ]
            for selection, result in zip(collections, pending, strict=True):
                try:
                    result.result()
                except GateFailure as failure:
                    if not keep_going or not failure.clean_closure:
                        for future in pending:
                            future.cancel()
                        raise
                    # A gate whose tests do not collect cannot run them.
                    failures.append(failure)
                    ordered.remove(selection)
                    if runtime.observation_commit is not None:
                        from tools.landing_verdicts import Unobserved, record_unobserved

                        ordinal, gate = selection
                        record_unobserved(
                            gate,
                            ordinal,
                            runtime.output_dir,
                            runtime.observation_commit,
                            Unobserved.COLLECTION,
                        )
    # A standalone farm exec has no parent integration grant. Even a
    # static command must take its CPU and RAM share when it can run
    # alongside all numbered targets. Preserve the plan's static ordering
    # for the mixed landing and postsubmit blocks.
    standalone = (
        not runtime.integration
        and runtime.mode is LandingMode.PRESUBMIT
        and runtime.try_run is None
    )
    light = []
    heavy = []
    for ordinal, gate in ordered:
        if not standalone and gate_resource_class(gate) == GATE_RESOURCE_CLASS:
            light.append((ordinal, gate))
        else:
            heavy.append((ordinal, gate))
    if len(heavy) > 1:
        history = recorded_gate_history(
            runtime.receipt_path.parent.glob("*.heavy.json")
        )
        heavy = cost_order(
            heavy,
            lambda gate: history.seconds.get(
                gate_cost_key(_local_command(0, gate, "", repo=runtime.repo).argv), 0.0
            ),
        )
    # The backend prebuild leads: no pytest batch may start before it.
    prebuild = backend_prebuild_command()
    heavy.sort(key=lambda entry: entry[1].command != prebuild)
    block = 0
    while block < len(light) and light[block][1].concurrent:
        block += 1
    pressure: dict[int, int] = {}
    if block >= 2:
        try:
            _run_executor_block(
                light[:block],
                runtime,
                gate_seconds,
                host_limit(),
                collect=keep_going,
            )
        except GateMemoryPressure as stop:
            if (
                runtime.mode is not LandingMode.POSTSUBMIT
                or not stop.peaks
                or runtime.cancelled()
            ):
                raise
            pressure.update(stop.peaks)
            # A cancelled independent sibling still needs its first execution.
            for ordinal, gate in light[:block]:
                if gate not in runtime.passed and ordinal not in pressure:
                    heavy.insert(0, (ordinal, gate))
        except GateFailure as failure:
            if not keep_going:
                raise
            failures.append(failure)
    else:
        block = 0
    deadlines: list[str] = []
    for ordinal, gate in light[block:]:
        _check_cancellation(runtime)
        try:
            _run_serial_gate(ordinal, gate, runtime, gate_seconds)
        except GateMemoryPressure as stop:
            if (
                runtime.mode is not LandingMode.POSTSUBMIT
                or not stop.peaks
                or runtime.cancelled()
            ):
                raise
            pressure.update(stop.peaks)
        except GateDeadline as exc:
            if not keep_going:
                raise
            deadlines.append(str(exc))
        except GateFailure as failure:
            if not keep_going:
                raise
            failures.append(failure)
    _check_cancellation(runtime)
    from molt.host_capacity import HostWorkClass, QueuePlace

    # A try keeps its place from its first batch to its last. Postsubmit and
    # worker proofs yield the host between their batches.
    if runtime.place is None and _batch_work_class(runtime) is HostWorkClass.TRY_RUN:
        own_place = QueuePlace()
    else:
        own_place = nullcontext(runtime.place)
    try:
        with own_place as place:
            _run_heavy_batches(
                heavy,
                runtime,
                gate_seconds,
                host_limit,
                keep_going,
                [(o, g, pressure[o]) for o, g in light if o in pressure],
                place,
            )
    except GateAdmissionDeadline as exc:
        if not failures:
            raise
        deadlines.append(str(exc))
    except GateFailure as failure:
        if not keep_going:
            not_run = [
                display(gate.command)
                for _ordinal, gate in heavy
                if gate not in runtime.passed
                and display(gate.command) not in failure.shown
            ]
            if not_run:
                runtime.say(
                    f"    not run after the first failure ({len(not_run)}): "
                    + "; ".join(not_run)
                )
        raise
    _check_cancellation(runtime)
    unproven = [*deadlines, *(item.diagnostic() for item in runtime.not_run)]
    if failures:
        failure = _collected_failure(failures)
        if unproven:
            failure.args = ("\n".join([str(failure), *unproven]),)
            failure.incomplete = True
        raise failure
    if deadlines:
        raise GateDeadline("\n".join(unproven))
    if runtime.not_run:
        raise GatesNotRun(runtime.not_run)


def _batch_work_class(runtime: GateRuntime) -> HostWorkClass:
    """The class of a batch that takes a share of the host."""
    from molt.host_capacity import HostWorkClass

    if runtime.try_run is not None:
        return HostWorkClass.TRY_RUN
    if runtime.work_class is not None:
        return runtime.work_class
    if runtime.mode is LandingMode.POSTSUBMIT:
        return HostWorkClass.POSTSUBMIT
    return HostWorkClass.DEVELOPMENT


def _run_heavy_batches(
    heavy: list[tuple[int, SelectedGate]],
    runtime: GateRuntime,
    gate_seconds: list[tuple[float, str]],
    host_limit: Callable[[], int],
    keep_going: bool,
    initial_replays: list[tuple[int, SelectedGate, int]],
    place: QueuePlace | None,
) -> None:
    from molt import host_capacity

    prebuild = backend_prebuild_command()
    failures = runtime.failed
    continuation = int(bool(initial_replays))
    try_run = runtime.try_run
    postsubmit = runtime.mode is LandingMode.POSTSUBMIT and try_run is None
    from collections import deque

    consumed = _consumed_builds(heavy, repo=runtime.repo)
    collect = keep_going and not runtime.retry_failures
    observe_budget = (
        _postsubmit_budget if postsubmit else host_capacity.HostBudget.observe
    )
    # Totals only: a later sample of live memory cannot change this answer.
    budget = (
        None
        if host_capacity.holds_slot(host_capacity.host_work_dir(runtime.repo))
        or not (initial_replays or (heavy and not _takes_integration_slot(runtime)))
        else observe_budget()
    )
    class_bytes = None if budget is None else budget.memory_bytes
    batches = list(
        _heavy_gate_batches(heavy, runtime, host_limit, class_bytes, collect=collect)
    )

    def fits(
        batch: list[tuple[int, SelectedGate]], demand: host_capacity.Demand | None
    ) -> bool:
        """Whether the class can hold the batch at all. Its gates share one
        floor, so all of them fit or none does."""
        if budget is None or demand is None:
            return True
        refusal = budget.never_fits(demand)
        if refusal is None:
            return True
        if not postsubmit or any(gate in consumed for _, gate in batch):
            shown = "; ".join(display(gate.command) for _, gate in batch)
            raise GateStopped(f"{refusal}: {shown}") from refusal
        for _, gate in batch:
            runtime.not_run.append(
                NotRun(gate, refusal.floor_bytes, refusal.class_bytes)
            )
            runtime.say(runtime.not_run[-1].diagnostic())
        return False

    pending: deque[
        tuple[list[tuple[int, SelectedGate]], host_capacity.Demand | None, int | None]
    ] = deque((batch, demand, None) for batch, demand in batches if fits(batch, demand))

    def class_of(lease: Lease | None) -> int | None:
        """All that the class holds. Inside a caller's slot that is its grant."""
        if budget is not None:
            return budget.memory_bytes
        return None if lease is None else lease.limit_bytes

    def replay(
        ordinal: int, gate: SelectedGate, peak: int, lease: Lease | None
    ) -> None:
        """Run a stopped gate alone with the whole class, so that a second
        stop measures the class and not the gates beside it."""
        whole = class_of(lease)
        declared = _gate_work_demand(
            gate, runtime.repo, 1, runtime.observations.get(gate), class_bytes=whole
        )
        demand = host_capacity.Demand(
            1,
            declared.bytes_per_cpu,
            memory_floor_bytes=max(declared.memory_bytes, whole or 0),
            declared_floor_bytes=declared.declared_floor_bytes,
        )
        if fits([(ordinal, gate)], demand):
            pending.appendleft(([(ordinal, gate)], demand, peak))

    for ordinal, gate, peak in reversed(initial_replays):
        replay(ordinal, gate, peak, runtime.host_lease)
    while pending:
        batch, demand, first_peak = pending.popleft()
        _check_cancellation(runtime)
        limit = runtime.admission_timeout
        deadline = time.monotonic() + limit if limit is not None else None

        def check_wait() -> None:
            _check_cancellation(runtime)
            if (
                limit is not None
                and deadline is not None
                and time.monotonic() >= deadline
            ):
                raise GateAdmissionDeadline(
                    f"red landing host admission reached its {limit:g} s deadline"
                )

        # Only a shared batch holds gates of two shapes under one demand.
        shared = (
            demand is not None
            and any(gate.changed_differential for _ordinal, gate in batch)
            and any(gate.pytest for _ordinal, gate in batch)
        )

        def on_wait(holder: str) -> None:
            if shared:
                serial = list(
                    _heavy_gate_batches(
                        [entry for entry in heavy if entry in batch],
                        runtime,
                        host_limit,
                        class_bytes,
                    )
                )
                # Queue again before this ticket goes, so no later arrival
                # comes first in between.
                if place is not None:
                    try:
                        place.reserve(serial[0][1])
                    except OSError as exc:
                        raise GateHandoverFailed(exc, runtime.passed, failures) from exc
                raise _SharedBatchHeld(holder, serial)
            runtime.report_phase(TryPhase.WAITING, holder)

        runtime.report_phase(TryPhase.WAITING, "the host's gate lease")
        with ExitStack() as slot:
            try:
                admission = slot.enter_context(
                    host_capacity.host_work_slot(
                        host_capacity.host_work_dir(runtime.repo),
                        label=try_run.label
                        if try_run
                        else f"{runtime.mode.value} gates ({runtime.repo.name})",
                        work=(
                            host_capacity.HostWorkClass.INTEGRATION
                            if demand is None
                            else _batch_work_class(runtime)
                        ),
                        say=runtime.say,
                        clock=try_run.clock if try_run else time.monotonic,
                        demand=demand,
                        observe_budget=observe_budget,
                        check_wait=(
                            check_wait
                            if postsubmit or deadline is not None or try_run is not None
                            else None
                        ),
                        on_wait=on_wait,
                        place=place,
                        custody=runtime.worker_cgroup,
                    )
                )
            except _SharedBatchHeld as held:
                # The admission itself refused, so no other job can come
                # between a check and the lease. The place keeps its arrival.
                # The class holds the whole batch, so it holds each serial part.
                runtime.say(f"    host-work: no shared batch beside {held}")
                pending.extendleft(
                    reversed([(gates, alone, None) for gates, alone in held.serial])
                )
                continue
            runtime.report_phase(TryPhase.RUNNING, "")
            if try_run is not None and admission.waited_seconds >= 1:
                runtime.say(
                    "    host-work: try-run gate group admitted after "
                    f"{admission.waited_seconds:.0f} s"
                )
            admitted = replace(
                runtime,
                host_lease=admission.lease or runtime.host_lease,
                lease_cgroup=admission.cgroup or runtime.lease_cgroup,
            )
            check_wait()
            remaining = batch
            while remaining:
                attempt = admitted
                if continuation:
                    phase = "try-run" if try_run else "postsubmit"
                    output = runtime.output_dir / f"{phase}-rest-{continuation}"
                    receipt = runtime.receipt_path
                    attempt = replace(
                        admitted,
                        output_dir=output,
                        # The try-run receipt inventory scans the evidence root.
                        receipt_path=receipt.with_stem(
                            f"{receipt.stem}.group-{continuation}"
                        )
                        if try_run
                        else output / receipt.name,
                    )
                continuation += 1
                try:
                    _run_heavy_gates(
                        remaining, attempt, gate_seconds, host_limit, collect=collect
                    )
                    break
                except GateMemoryPressure as stop:
                    if not postsubmit or runtime.cancelled() or not stop.peaks:
                        raise
                    lease = admitted.host_lease
                    grant = None if lease is None else lease.limit_bytes
                    whole = class_of(lease)
                    if first_peak is not None or (
                        len(remaining) == 1
                        and lease is not None
                        and lease.cpus == 1
                        and grant is not None
                        and whole is not None
                        and grant >= whole
                    ):
                        # The gate ran alone with one worker and the class, so
                        # no narrower run is left.
                        ((ordinal, gate),) = remaining
                        if (
                            not keep_going
                            or grant is None
                            or set(stop.peaks) != {ordinal}
                            or gate in consumed
                        ):
                            raise
                        peak = stop.peaks[ordinal]
                        passed = runtime.passes.get(gate)
                        if passed is None or passed > grant:
                            # No run ever fitted here. The stop measures the
                            # class: it is no verdict on main's commits.
                            runtime.not_run.append(
                                NotRun(gate, grant, whole, stopped_bytes=peak)
                            )
                            runtime.say(runtime.not_run[-1].diagnostic())
                            break
                        # It fitted before, so the product grew: main is red.
                        # The unit names the whole gate even when its JUnit
                        # was never written.
                        from tools.landing_verdicts import (
                            GateMemoryStop,
                            record_memory_stop,
                        )

                        if runtime.observation_commit is None:
                            raise
                        record_memory_stop(
                            gate,
                            ordinal,
                            attempt.output_dir,
                            runtime.observation_commit,
                            GateMemoryStop(
                                first_peak or peak,
                                peak,
                                gate.differential
                                or gate_runs_pytest(gate, repo=runtime.repo),
                            ),
                        )
                        failure = CandidateFailure(
                            f"{stop}\nstopped at {peak} bytes with a grant of "
                            f"{grant} bytes; it passed before at {passed} bytes"
                        )
                        failure.shown = stop.shown
                        failures.append(failure)
                        break
                    waiting = [(o, g) for o, g in remaining if g not in runtime.passed]
                    siblings = [(o, g) for o, g in waiting if o not in stop.peaks]
                    if siblings:
                        pending.appendleft((siblings, demand, None))
                    for ordinal, gate in reversed(waiting):
                        if ordinal in stop.peaks:
                            replay(
                                ordinal, gate, stop.peaks[ordinal], admitted.host_lease
                            )
                    break
                except GateFailure as failure:
                    if collect and failure.clean_closure:
                        failures.append(failure)
                        break
                    # Every pytest gate consumes the prebuild's backend.
                    if (
                        not keep_going
                        or runtime.cancelled()
                        or not failure.clean_closure
                        or display(prebuild) in failure.shown
                    ):
                        raise
                    failed = {
                        display(gate.command)
                        for _ordinal, gate in remaining
                        if display(gate.command) in failure.shown
                    }
                    if not failed:
                        raise
                    failures.append(failure)
                    remaining = [
                        (ordinal, gate)
                        for ordinal, gate in remaining
                        if gate not in runtime.passed
                        and display(gate.command) not in failed
                    ]
            if place is not None and (pending or runtime.arm_follows):
                try:
                    place.reserve(pending[0][1] if pending else None)
                except OSError as exc:
                    raise GateHandoverFailed(exc, runtime.passed, failures) from exc


def _postsubmit_budget() -> HostBudget:
    from molt.host_capacity import HostBudget

    return postsubmit_class(HostBudget.observe())


def postsubmit_class(host: HostBudget) -> HostBudget:
    """Keep half the CPUs and one Cargo tree free for a concurrent landing."""
    return replace(
        host,
        cpus=max(1, host.cpus // 2),
        memory_bytes=None
        if host.memory_bytes is None
        else max(host.memory_bytes // 2, host.memory_bytes - LOCAL_CARGO_GATE_BYTES),
    )


def _run_heavy_gates(
    heavy: list[tuple[int, SelectedGate]],
    runtime: GateRuntime,
    gate_seconds: list[tuple[float, str]],
    host_limit: Callable[[], int],
    *,
    collect: bool = False,
) -> None:
    """Run the heavy block; on a failure, retry what failed, then run the
    gates the stop cancelled, until every gate passed or one fails for good.

    A test that passes alone failed on the load beside it or on a flake, not
    on the candidate (Chromium's retry rule; Bazel's flaky-test attempts); a
    second failure is the candidate's and raises at once. A failed pytest gate
    whose JUnit names its failed tests reruns only those tests, alone
    (``_isolate_tests``), in any round: on 2026-11-14 a whole-gate retry spent
    449.8 s on one flaky test, and a flake in the gates a stop had cancelled
    failed a lane outright after 905 s. A failed changed-crate-tests gate
    whose last line names its failed tests reruns only those, alone
    (``_isolate_cargo_tests``): on 2026-11-15 a whole rerun spent 808.2 s to
    fail the same two tests again. An incomplete result stops immediately.
    Only a measured memory stop reruns the whole gate alone, with
    the host's free memory as its share (``_retry_whole_gates``). Custody, closure,
    cancellation and runner faults stop at once: a retry must never hide
    them, so a failure retries only with a clean closure. The one exception
    is the cleanup of a gate this block's own stop cancelled: it permits a
    test-level rerun, never a whole one, and is kept as the failure's note.
    """
    block = list(heavy)
    rounds = 0
    while True:
        kind = ("heavy", "heavy-rest")[min(rounds, 1)] + (
            f"-{rounds}" if rounds > 1 else ""
        )
        log_dir = runtime.output_dir if rounds == 0 else runtime.output_dir / kind
        try:
            _run_executor_block(
                block,
                runtime,
                gate_seconds,
                host_limit(),
                receipt_kind=kind,
                log_dir=log_dir,
                collect=collect,
            )
            return
        except (GateFailure, GateMemoryPressure) as failure:
            if (
                isinstance(failure, GateMemoryPressure)
                and runtime.mode is LandingMode.POSTSUBMIT
            ):
                raise
            if not runtime.retry_failures:
                raise
            # A gate this block's stop cancelled mid-compile leaves an
            # unresolved Cargo cleanup (batch 04f8f19ff9 lost a flake's rerun
            # this way); that permits only a test-level rerun of the failed
            # gate, and the cancelled gates rerun under their own guards.
            tests_only = (
                isinstance(failure, GateFailure)
                and not failure.clean_closure
                and failure.stop_cleanup_only
            )
            if runtime.cancelled() or (
                isinstance(failure, GateFailure)
                and not failure.clean_closure
                and not tests_only
            ):
                raise
            failed = [
                (ordinal, gate)
                for ordinal, gate in block
                if display(gate.command) in failure.shown
            ]
            if not failed:
                raise
            whole: list[tuple[int, SelectedGate]] = []
            for ordinal, gate in failed:
                tests = (
                    _failed_tests(gate, ordinal, log_dir, runtime)
                    if isinstance(failure, GateFailure)
                    else None
                )
                rerun = (
                    _failed_cargo_tests(ordinal, log_dir)
                    if tests is None and isinstance(failure, GateFailure)
                    else None
                )
                if tests is not None and isinstance(failure, GateFailure):
                    _isolate_tests(
                        ordinal, gate, tests, failure, runtime, gate_seconds, host_limit
                    )
                elif rerun is not None and isinstance(failure, GateFailure):
                    _isolate_cargo_tests(
                        ordinal, gate, rerun, failure, runtime, gate_seconds
                    )
                elif isinstance(failure, GateMemoryPressure):
                    whole.append((ordinal, gate))
                else:
                    raise
            if whole:
                _retry_whole_gates(whole, failure, runtime, gate_seconds, rounds)
        rounds += 1
        # Each round passes or raises on every gate it names as failed.
        block = [
            (ordinal, gate) for ordinal, gate in heavy if gate not in runtime.passed
        ]
        if not block:
            return


def _retry_whole_gates(
    failed: list[tuple[int, SelectedGate]],
    first: GateMemoryPressure,
    runtime: GateRuntime,
    gate_seconds: list[tuple[float, str]],
    rounds: int = 0,
) -> None:
    runtime.say(
        f"    retry: {len(failed)} failed heavy gate(s) alone after: "
        f"{str(first).splitlines()[0]}"
    )
    # Alone, a memory-stopped gate holds the whole block grant as its limit.
    try:
        _run_executor_block(
            failed,
            runtime,
            gate_seconds,
            1,
            receipt_kind="heavy-retry" + (f"-{rounds}" if rounds else ""),
            log_dir=runtime.output_dir / "heavy-retry",
        )
    except BaseException as second:
        second.add_note(f"first attempt, beside other gates: {first}")
        raise
    runtime.say(
        "    retry passed: the first failure was load or a flake, not the "
        f"candidate: {str(first).splitlines()[0]}"
    )
    log_dir = runtime.output_dir / "heavy-retry"
    for ordinal, gate in failed:
        path = junit_path(
            last_gate_attempt_directory(runtime.output_dir, ordinal), ordinal
        )
        nodes = _failed_nodes(path)
        _record_flake(runtime, gate, nodes or (), evidence=log_dir)


@dataclass(frozen=True)
class FailedTests:
    """What one failed pytest gate's JUnit proves."""

    failed: tuple[str, ...]
    # Every test the run reported, the failed ones included.
    reported: frozenset[str]
    # Whether tests may remain unrun: pytest exit 2 (xdist's maxfail stop),
    # or exit 1 under --maxfail/-x.
    interrupted: bool


#: Isolation rounds per gate: a continuation that keeps failing new tests is
#: a host or a candidate problem, not a flake.
ISOLATION_ROUNDS = 3


def _failed_nodes(path: Path) -> tuple[str, ...] | None:
    from molt.pytest_junit import PytestOutcome, junit_outcomes

    try:
        outcomes = junit_outcomes(path)
    except ValueError:
        return None
    return tuple(
        sorted(
            node
            for node, outcome in outcomes.items()
            if outcome is PytestOutcome.FAILED
        )
    )


def _failed_tests(
    gate: SelectedGate, ordinal: int, log_dir: Path, runtime: GateRuntime
) -> FailedTests | None:
    """The failed tests of a pytest gate's run, or None when its JUnit cannot
    name them: no report, a collection error, or a report without the node
    IDs that prove the checkout's plugin can select tests
    (``molt.pytest_junit``)."""
    from molt.pytest_junit import PytestOutcome, junit_outcomes

    if not gate_runs_pytest(gate, repo=runtime.repo):
        return None
    path = junit_path(last_gate_attempt_directory(log_dir, ordinal), ordinal)
    if not path.is_file():
        return None
    try:
        outcomes = junit_outcomes(path)
    except ValueError as exc:
        runtime.say(f"    no test-level retry: {exc}")
        return None
    failed = tuple(
        sorted(
            node
            for node, outcome in outcomes.items()
            if outcome is PytestOutcome.FAILED
        )
    )
    if not failed:
        return None
    return FailedTests(failed, frozenset(outcomes), _stops_early(gate, runtime.repo))


def _stops_early(gate: SelectedGate, repo: Path) -> bool:
    import shlex

    from molt.pytest_memory_guard_bootstrap import _pytest_argument_parser
    from tools.proof_command_argv import pytest_arguments

    argv = shlex.split(gate.command) if isinstance(gate.command, str) else gate.command
    arguments = pytest_arguments(argv, root=repo)
    if arguments is None:
        return True
    namespace, _unknown = _pytest_argument_parser(True).parse_known_and_unknown_args(
        list(arguments)
    )
    return bool(getattr(namespace, "maxfail", 0))


def _isolate_tests(
    ordinal: int,
    gate: SelectedGate,
    tests: FailedTests,
    first: GateFailure,
    runtime: GateRuntime,
    gate_seconds: list[tuple[float, str]],
    host_limit: Callable[[], int],
) -> None:
    """Rerun ``tests.failed`` alone, then what an early stop left unrun.

    The failed tests rerun in one serial process, selected by node ID; a
    second failure is the candidate's. The continuation reruns the gate's own
    command minus every reported test. Both keep the gate's argv, so its
    options, markers and cohort collect as before. On success the gate counts
    as passed, its log is the last run's, and the flake is recorded.
    """
    import shlex

    from molt.file_publication import atomic_write_bytes

    shown = display(gate.command)
    base = (
        tuple(shlex.split(gate.command))
        if isinstance(gate.command, str)
        else tuple(gate.command)
    )
    state = runtime.output_dir / f"gate-{ordinal:03d}.isolation"
    reported = set(tests.reported)
    interrupted = tests.interrupted or first.returncode == 2
    failed = tests.failed
    log: Path | None = None

    def write(name: str, nodes: Sequence[str]) -> str:
        path = state / name
        atomic_write_bytes(path, (json.dumps(sorted(nodes)) + "\n").encode("utf-8"))
        return str(path)

    def run(kind: str, argv: tuple[str, ...], host: int) -> tuple[GateRuntime, Path]:
        log_dir = state / kind
        sub = replace(runtime, passed=[], passed_logs={})
        _run_executor_block(
            [(ordinal, replace(gate, command=argv, collection_command=None))],
            sub,
            gate_seconds,
            host,
            receipt_kind=f"gate-{ordinal:03d}.{kind}",
            log_dir=log_dir,
        )
        return sub, log_dir

    for attempt in range(1, ISOLATION_ROUNDS + 1):
        runtime.say(
            f"    retry alone: {len(failed)} failed test(s) of {shown}: "
            + ", ".join(failed[:5])
            + (" ..." if len(failed) > 5 else "")
        )
        isolated = with_pytest_options(
            base,
            "-n",
            "0",
            "--molt-run-nodes=" + write(f"run-{attempt}.json", failed),
            repo=runtime.repo,
        )
        try:
            sub, _log_dir = run(f"isolate-{attempt}", isolated, 1)
        except BaseException as second:
            if isinstance(second, (GateFailure, GateMemoryPressure)):
                second.shown = (shown,)
            second.add_note(f"first attempt, beside other gates: {first}")
            raise
        log = next(iter(sub.passed_logs.values()), log)
        runtime.say(
            "    retry passed: the failure was load or a flake, not the "
            f"candidate: {', '.join(failed)}"
        )
        _record_flake(runtime, gate, failed, evidence=state)
        if not interrupted:
            break
        reported.update(failed)
        rest = with_pytest_options(
            base,
            "--molt-skip-nodes=" + write(f"skip-{attempt}.json", sorted(reported)),
            repo=runtime.repo,
        )
        runtime.say(
            f"    continue: {shown} without its {len(reported)} reported test(s)"
        )
        try:
            sub, _log_dir = run(f"continue-{attempt}", rest, host_limit())
            log = next(iter(sub.passed_logs.values()), log)
            break
        except (GateFailure, GateMemoryPressure) as again:
            again.shown = (shown,)
            if isinstance(again, GateMemoryPressure) or not again.clean_closure:
                raise
            more = _failed_tests(
                replace(gate, command=rest),
                ordinal,
                state / f"continue-{attempt}",
                runtime,
            )
            if more is None or attempt == ISOLATION_ROUNDS:
                again.add_note(f"first attempt, beside other gates: {first}")
                raise
            failed = more.failed
            reported.update(more.reported)
            interrupted = more.interrupted or again.returncode == 2
    runtime.passed.append(gate)
    if log is not None:
        runtime.passed_logs[shown] = log
    runtime.ok(f"gate passed after a test-level retry: {shown}")


def _failed_cargo_tests(ordinal: int, log_dir: Path) -> Path | None:
    """The stdout log of a failed changed-crate-tests run whose last line
    names its failed tests (``failed_tests``), or None."""
    from tools.check_changed_crate_tests import terminal_result

    log = (
        last_gate_attempt_directory(log_dir, ordinal) / f"gate-{ordinal:03d}.stdout.log"
    )
    try:
        record = terminal_result(log.read_text(encoding="utf-8", errors="replace"))
    except OSError:
        return None
    if record and record.get("failed_tests"):
        return log
    return None


def _isolate_cargo_tests(
    ordinal: int,
    gate: SelectedGate,
    log: Path,
    first: GateFailure,
    runtime: GateRuntime,
    gate_seconds: list[tuple[float, str]],
) -> None:
    """Rerun only the failed tests ``log`` names, alone and one at a time; a
    second failure is the candidate's. On success the gate counts as passed
    and the flake is recorded."""
    import shlex

    from tools.check_changed_crate_tests import COMMAND, RERUN_OPTION, terminal_result

    shown = display(gate.command)
    # The log names the failed tests, so the crate-test tool reruns them
    # itself. Appending the option to the gate's own command put it after a
    # consumer gate's `--` as a path, and `git ls-files` refused it (exit 128,
    # molt-linux 2026-12-11).
    rerun = (*COMMAND, RERUN_OPTION, str(log))
    command: str | tuple[str, ...] = (
        shlex.join(rerun) if isinstance(gate.command, str) else rerun
    )
    record = terminal_result(log.read_text(encoding="utf-8"))
    if not record or not record.get("failed_tests"):
        raise DriverError(f"lost the failed cargo test selection from {log}")
    tests = [name for rerun in record["failed_tests"] for name in rerun["tests"]]
    runtime.say(
        f"    retry alone: {len(tests)} failed Rust test(s) of {shown}: "
        + ", ".join(tests[:5])
        + (" ..." if len(tests) > 5 else "")
    )
    state = runtime.output_dir / f"gate-{ordinal:03d}.isolation"
    sub = replace(runtime, passed=[], passed_logs={})
    try:
        _run_executor_block(
            [(ordinal, replace(gate, command=command, collection_command=None))],
            sub,
            gate_seconds,
            1,
            receipt_kind=f"gate-{ordinal:03d}.rerun",
            log_dir=state,
        )
    except BaseException as second:
        if isinstance(second, (GateFailure, GateMemoryPressure)):
            second.shown = (shown,)
        second.add_note(f"first attempt, beside other gates: {first}")
        raise
    runtime.say(
        "    retry passed: the failure was load or a flake, not the "
        f"candidate: {', '.join(tests)}"
    )
    _record_flake(runtime, gate, tests, evidence=state)
    runtime.passed.append(gate)
    log_path = next(iter(sub.passed_logs.values()), None)
    if log_path is not None:
        runtime.passed_logs[shown] = log_path
    runtime.ok(f"gate passed after a test-level retry: {shown}")


def _record_programs_passed_at_one_job(
    runtime: GateRuntime, gate: SelectedGate, stdout: Path
) -> None:
    """The harness reran them inside the gate, so no retry here names them."""
    try:
        programs = programs_passed_at_one_job(gate, stdout)
    except ValueError as exc:
        # A failed gate can leave a torn log. Its own verdict stands.
        runtime.say(f"    no record of runs at one job: {exc}")
        return
    for program, result in programs.items():
        runtime.say(f"    flaky: {program} {result}")
    if programs:
        _record_flake(runtime, gate, tuple(programs), evidence=stdout)


def _record_flake(
    runtime: GateRuntime, gate: SelectedGate, nodes: Sequence[str], *, evidence: Path
) -> None:
    """Append one passed retry to the run's ``flakes.json``: postsubmit reads
    it so a test that passed alone never reads as main's failure, and the
    nodes are what a flake owner routes."""
    from molt.file_publication import atomic_write_bytes

    path = flakes_path(runtime.output_dir)
    try:
        records = json.loads(path.read_text(encoding="utf-8"))
    except FileNotFoundError:
        records = []
    records.append(
        {"gate": display(gate.command), "tests": list(nodes), "evidence": str(evidence)}
    )
    atomic_write_bytes(path, (json.dumps(records, indent=2) + "\n").encode("utf-8"))


def flakes_path(output_dir: Path) -> Path:
    return output_dir / "flakes.json"


# A postsubmit run's farm share (tools/molt_dev_queue.py): the farm host's
# collected gate logs and JUnit, one more evidence root of the same run.
FARM_EVIDENCE_DIRECTORY = "farm"
POSTSUBMIT_FALLBACK_EVIDENCE_DIRECTORY = "postsubmit-fallback"


def gate_evidence_directories(output_dir: Path) -> tuple[Path, ...]:
    """The known attempt namespaces of one run, never arbitrary descendants.

    Development gate groups retain their own heavy rounds and test
    isolation. Every reader uses this inventory so a later failed test and a
    passed retry's flake record retain the same evidence scope.
    """
    roots = tuple(
        root
        for base in (
            output_dir,
            output_dir / FARM_EVIDENCE_DIRECTORY,
            output_dir / POSTSUBMIT_FALLBACK_EVIDENCE_DIRECTORY,
        )
        for root in (
            base,
            *_numbered_attempt_directories(base, "postsubmit-rest-"),
            *_numbered_attempt_directories(base, "try-run-rest-"),
        )
    )
    directories: list[Path] = []
    for root in roots:
        directories.extend((root, root / "heavy-retry", root / "heavy-rest"))
        directories.extend(_numbered_attempt_directories(root, "heavy-rest-"))
        for state in sorted(root.glob("gate-*.isolation")):
            if (
                not state.name.removeprefix("gate-")
                .removesuffix(".isolation")
                .isdecimal()
            ):
                continue
            directories.append(state)
            directories.extend(_numbered_attempt_directories(state, "isolate-"))
            directories.extend(_numbered_attempt_directories(state, "continue-"))
    for directory in tuple(directories):
        directories.extend(_numbered_attempt_directories(directory, "attempt-"))
    return tuple(path for path in directories if path.is_dir())


def recorded_flaky_tests(
    output_dir: Path, *, directories: tuple[Path, ...] | None = None
) -> frozenset[str]:
    """The tests a retry of this run passed (``_record_flake``)."""
    nodes: set[str] = set()
    for directory in (
        gate_evidence_directories(output_dir) if directories is None else directories
    ):
        path = flakes_path(directory)
        if path.is_file():
            records = json.loads(path.read_text(encoding="utf-8"))
            nodes.update(node for record in records for node in record["tests"])
    return frozenset(nodes)


def _run_serial_gate(
    ordinal: int,
    gate: SelectedGate,
    runtime: GateRuntime,
    gate_seconds: list[tuple[float, str]],
    *,
    collection: str | None = None,
) -> None:
    """Run one gate, or its collection with its evidence in ``collection``."""
    if not collection and _settled_base(
        ordinal, gate, runtime, gate_seconds, runtime.output_dir
    ):
        return
    if (
        not collection
        and runtime.base_controller
        and _reuse_result(
            ordinal, gate, None, runtime, gate_seconds, runtime.output_dir
        )
    ):
        return
    cmd = gate.collection_command if collection else gate.command
    assert cmd is not None
    if not collection:
        cmd = _pytest_report_command(cmd, gate, runtime, ordinal, runtime.output_dir)
    assert isinstance(gate.cargo_target_access, CargoTargetAccess)
    phase = "collection" if collection else "gate"
    shown = display(cmd)
    runtime.check_source()
    paths = (
        ()
        if collection
        or gate.pytest
        or gate.cargo_target_access is not CargoTargetAccess.SHARED
        else runtime.cargo_outputs.get(gate.toolchains, ())
    )
    required = runtime.capacity_requirements.get(gate.toolchains, 0)
    profile = runtime.backend_cargo_profile(gate)
    environment = runtime.environment_for(gate, profile)
    before = _admit_gate_launch_capacity(runtime, paths, environment, shown)
    started = time.monotonic()
    details = gate_details(ordinal, gate)
    if profile is not None:
        details["backend_cargo_profile"] = profile.value
    if collection:
        details["command"] = {"kind": "argv", "argv": list(cmd)}
    details.update(attempt=1, directory=collection or ".")
    runtime.progress.emit(f"{phase}_started", **details)
    rc = None
    outcome: GateOutcome | None = None
    classified: dict[str, Any] = {}
    streams, stream_error = prepare_gate_streams(
        runtime.output_dir / collection if collection else runtime.output_dir,
        ordinal,
    )
    record = stream_record(streams, stream_error)
    environment = gate_result_environment(
        gate,
        environment,
        streams[0] if streams else None,
        deadline_s=runtime.gate_deadline_s(),
    )
    try:
        outcome = _run_gate_workspace(
            runtime,
            None if collection else ordinal,
            gate,
            cmd,
            environment,
            runtime.cancelled,
            streams,
        )
        classified = _classify_gate(
            outcome,
            runtime.toolchain_policies,
            cancel_requested=runtime.cancelled(),
            cargo_target_access=gate.cargo_target_access,
            selected=gate,
        )
        if outcome.guard_result.timed_out:
            runtime.timed_out.add(gate)
        rc = outcome.returncode
        if not collection:
            _observe_attempt(
                runtime, gate, ordinal, runtime.output_dir, outcome, classified
            )
    finally:
        elapsed = time.monotonic() - started
        completed = outcome if rc is not None else None
        runtime.progress.emit(
            f"{phase}_finished",
            **details,
            **record,
            **classified,
            returncode=rc,
            duration_seconds=elapsed,
            peak_rss_bytes=None if completed is None else completed.peak_rss_bytes,
            descendants_closed=(
                completed is not None and completed.guard_result.descendants_closed
            ),
            dropped_output_bytes=(
                None
                if completed is None
                else completed.guard_result.dropped_output_bytes
            ),
        )
        if paths:
            runtime.observe_capacity(
                paths,
                required_bytes=required,
                phase="after",
                gate=shown,
                before=before,
            )
    # A cancelled gate reached no outcome; as in an executor block, its time
    # is no gate's result.
    verdict = GateVerdict.decide(classified)
    if not collection and verdict is not GateVerdict.CANCELLED:
        gate_seconds.append((elapsed, shown))
        runtime.exit_codes[shown] = rc
    runtime.check_source()
    if classified["cancellation_cleanup"] is not None:
        if runtime.cancelled():
            raise _cancellation(
                runtime, (f"{shown}: {classified['cancellation_cleanup']}",)
            )
        raise DriverError(
            f"guard cancellation cleanup failed: {classified['cancellation_cleanup']}"
        )
    # A cancellation arriving after a closed success belongs to the next
    # gate. Record the completed command before reporting what remains.
    if verdict is GateVerdict.CANCELLED:
        _check_cancellation(runtime)
        raise DriverError(f"unexpected cancellation: {shown}")
    if (
        outcome.guard_result.timed_out
        and outcome.guard_result.descendants_closed is True
    ):
        limit = runtime.admission_timeout
        bound = f"{limit:g} s " if limit is not None else ""
        raise GateDeadline(f"gate reached its {bound}deadline: {shown}")
    if (
        not collection
        and runtime.mode is LandingMode.POSTSUBMIT
        and (peak := _closed_memory_peak(outcome, classified, gate, runtime))
        is not None
    ):
        raise GateMemoryPressure(
            str(classified["failure_reason"]), (shown,), {ordinal: peak}
        )
    if verdict not in (GateVerdict.PASSED, GateVerdict.FAILED):
        raise DriverError(f"gate runner stopped: {classified['failure_reason']}")
    if streams is not None:
        _record_programs_passed_at_one_job(runtime, gate, streams[0])
    if verdict is GateVerdict.FAILED:
        runtime.say(f"    gate: {shown}")
        sys.stderr.write(gate_failure_report(outcome, record))
        sys.stderr.flush()
        timings = [*gate_seconds, (elapsed, shown)] if collection else gate_seconds
        failure = gate_failure(rc, elapsed, shown, timings, record, outcome)
        failure.clean_closure = outcome.guard_result.descendants_closed is True
        raise failure
    if not collection:
        runtime.passed.append(gate)
        if streams is not None:
            runtime.passed_logs[display(gate.command)] = streams[0]
    runtime.ok(
        f"pytest collection passed in {elapsed:.1f} s (execution still required): {shown}"
        if collection
        else f"gate passed in {elapsed:.1f} s: {shown}"
    )


@dataclass(frozen=True)
class _ResourcePolicy:
    name: str
    max_parallel: int


@dataclass(frozen=True)
class _LocalGatePlan:
    receipt_schema: str
    executor_max_workers: int
    resource_policies: tuple[_ResourcePolicy, ...]
    toolchain_policies: tuple[Any, ...] = ()


@dataclass(frozen=True)
class _LocalGateCommand:
    id: str
    family: str
    data: dict[str, Any]
    argv: tuple[str, ...]
    gate: Any
    ordinal: int
    dependencies: tuple[str, ...] = ()
    evidence_outputs: tuple[str, ...] = ()


def _local_plan(
    runtime: GateRuntime, classes: dict[str, int], host: int
) -> _LocalGatePlan:
    ceiling = min(host, sum(classes.values()), runtime.executor_max_workers or host)

    def limit(name: str) -> int:
        if name == CARGO_GATE_RESOURCE_CLASS:
            return min(ceiling, _local_cargo_gates())
        if (
            name == PYTEST_GATE_RESOURCE_CLASS
            and runtime.integration
            and runtime.mode is LandingMode.PRESUBMIT
        ):
            # The landing already owns this host's grant. Its Python sessions
            # share that grant through the executor's CPU and memory admission.
            # The proof plan's Python slot count still models CI.
            return ceiling
        return min(ceiling, runtime.resource_limits.get(name, ceiling))

    return _LocalGatePlan(
        receipt_schema=proof_receipts.RECEIPT_SCHEMA,
        executor_max_workers=ceiling,
        resource_policies=tuple(
            _ResourcePolicy(name, limit(name)) for name in sorted(classes)
        ),
    )


def _local_cargo_gates() -> int:
    """Cargo gates this host runs at once (``LOCAL_CARGO_GATE_BYTES`` each)."""
    from molt import host_capacity

    return min(
        LOCAL_CARGO_GATES,
        host_capacity.worker_count(
            bytes_per_worker=LOCAL_CARGO_GATE_BYTES,
            headroom_bytes=host_capacity.headroom_bytes(
                host_capacity.memory_capacity()
            ),
        ),
    )


def gate_key(
    gate: SelectedGate,
    *,
    repo: Path,
    mode: LandingMode,
    toolchains: Mapping[str, Mapping[str, Any]],
    tree: str,
    commit: str | None,
) -> str:
    """The result key (``tools.gate_result_cache``) of ``gate`` over ``tree``.

    The landing and the consumer gate both key a pass here, so a pass the
    consumer gate records for a tree is the pass a landing of that tree
    looks up. ``toolchains`` are the admitted fingerprints
    (``GateConfig.prepare``). A pytest gate narrows its inputs to the
    dependency graph of ``commit`` at presubmit; without a commit, and for
    every other gate, the inputs are the whole tree.
    """
    from tools import gate_result_cache
    from tools.proof_command_argv import pytest_arguments
    from tools.proof_plan import _normalized_arch, _normalized_os

    argv = gate.command if isinstance(gate.command, str) else list(gate.command)
    arguments = (
        pytest_arguments(argv, root=repo)
        if gate_runs_pytest(gate, repo=repo) and not isinstance(argv, str)
        else None
    )
    graph = None
    targets: list[str] = []
    # Postsubmit is the oracle for presubmit keys: it narrows nothing, so it
    # reuses only a pass of the same tree (a retry of the same range).
    if arguments is not None and mode is LandingMode.PRESUBMIT and commit is not None:
        from tools.test_dependency_graph import cached_graph

        graph = cached_graph(repo, commit=commit)
        targets = [
            word
            for word in arguments
            if not word.startswith("-") and (word.startswith("tests/") or ".py" in word)
        ]
    profile = backend_cargo_profile(gate, mode)
    access = gate.cargo_target_access
    facts = {
        "argv": argv,
        "toolchains": {name: toolchains.get(name) for name in gate.toolchains},
        "cargo_target_access": None if access is None else access.value,
        "backend_cargo_profile": None if profile is None else profile.value,
        "mode": mode.value,
        "host": [_normalized_os(), _normalized_arch()],
    }
    inputs = gate_result_cache.declared_inputs(graph, targets, tree)
    return gate_result_cache.gate_key(facts, inputs)


def _gate_key(gate: SelectedGate, runtime: GateRuntime) -> str | None:
    """The gate's result key, or None for a gate whose pass is a product
    other gates consume (the backend prebuild)."""
    if (
        runtime.base_controller
        or runtime.result_cache is None
        or gate.command == backend_prebuild_command()
    ):
        return None
    source = runtime.source_identity()
    return gate_key(
        gate,
        repo=runtime.repo,
        mode=runtime.mode,
        toolchains=runtime.toolchains,
        tree=source["tree"],
        commit=source["commit"],
    )


def _base_observation(
    gate: SelectedGate, ordinal: int, runtime: GateRuntime
) -> BaseObservation | None:
    if (
        not runtime.base_controller
        or not runtime.observation_commit
        or runtime.result_cache is None
        or ordinal in runtime.products
        or gate.command == backend_prebuild_command()
    ):
        return None
    from tools.gate_result_cache import BaseObservation
    from tools.landing_verdicts import execution_cell

    digest = (
        runtime.inventories.get(gate.collection_command)
        if gate.collection_command
        else None
    )
    if gate_runs_pytest(gate, repo=runtime.repo) and digest is None:
        return None
    selection = _open_nodes(gate, runtime)
    return BaseObservation.bind(
        runtime.result_cache,
        base=runtime.observation_commit,
        controller=runtime.base_controller,
        cell=execution_cell(gate),
        # One slot per stride. The key names the nodes that ran and the rest.
        gate=replace(gate, settled=(), known=()).record(),
        toolchains=runtime.toolchains,
        inventory=digest,
        part=None if selection is None else (selection.nodes, selection.settled),
    )


@dataclass(frozen=True, slots=True)
class OpenNodes:
    """What one base collection left for its replays to observe."""

    # Sorted: each replay part strides them.
    nodes: tuple[str, ...]
    # Every other collected node, sorted: the candidate passed it, or a mark
    # stops it here. No partial replay runs one.
    settled: tuple[str, ...]
    # The base has files that do not collect. Only a run states them.
    uncollected: bool = False

    @classmethod
    def read(
        cls, gate: SelectedGate, answer: Mapping[str, Sequence[str]]
    ) -> OpenNodes | None:
        """``None`` when ``gate`` must run whole.

        ``answer`` is what ``--molt-replay-open`` wrote. A node the candidate
        reported and this base did not collect can hide behind a probe of the
        host. It is no lost pass only if the candidate passed it.
        """
        collected = set(answer["collected"])
        if not set(gate.known) - collected <= set(gate.settled):
            return None
        still_open = set(answer["open"])
        return cls(tuple(sorted(still_open)), tuple(sorted(collected - still_open)))

    def part(self, gate: SelectedGate) -> OpenNodes | None:
        """The open nodes of this gate's stride (``landing_verdicts._base_parts``).

        ``None`` when the stride must run whole: it is the only one, and its
        session has one worker. Such a session runs its tests in a fixed
        order, and an open test can need an earlier one. A gate without a
        grant ran where nothing bound its workers, so it may be serial too.
        """
        (stride,) = (
            arg.partition("=")[2]
            for arg in gate.argv
            if arg.startswith("--molt-replay-part=")
        )
        index, count = map(int, stride.split("/"))
        grant = gate.pytest_grant
        if self.nodes and count == 1 and (grant is None or grant.workers <= 1):
            return None
        return replace(self, nodes=self.nodes[index::count])


def _open_nodes(gate: SelectedGate, runtime: GateRuntime) -> OpenNodes | None:
    """The nodes this base replay runs, or ``None`` for a whole gate.

    The collection answered for one settled list and one report. A replay
    that carries other lists, or none, has no answer and runs whole.
    """
    if not gate.settled or gate.collection_command is None:
        return None
    found = runtime.open_nodes.get((gate.collection_command, gate.settled, gate.known))
    return None if found is None else found.part(gate)


def _settled_base(
    ordinal: int,
    gate: SelectedGate,
    runtime: GateRuntime,
    gate_seconds: list[tuple[float, str]],
    log_dir: Path,
) -> bool:
    """Close a base replay that has no open node.

    No result of it can change the verdict (``landing_verdicts.settled_nodes``).
    It records its settled nodes as not run and stores nothing: there is no
    run to reuse.
    """
    selection = _open_nodes(gate, runtime)
    if (
        selection is None
        or selection.nodes
        or selection.uncollected
        or runtime.observation_commit is None
    ):
        return False
    from tools.landing_verdicts import record_settled

    log_dir.mkdir(parents=True, exist_ok=True)
    record_settled(
        gate, log_dir, ordinal, runtime.observation_commit, selection.settled
    )
    shown = display(gate.command)
    stdout = log_dir / f"gate-{ordinal:03d}.stdout.log"
    stdout.write_text(
        "not run: the candidate passed every test this base could pass\n",
        encoding="utf-8",
    )
    runtime.passed.append(gate)
    runtime.passed_logs[shown] = stdout
    gate_seconds.append((0.0, shown))
    runtime.ok(f"base has no test the candidate did not pass: {shown}")
    return True


def _reuse_result(
    ordinal: int,
    gate: SelectedGate,
    key: str | None,
    runtime: GateRuntime,
    gate_seconds: list[tuple[float, str]],
    log_dir: Path,
) -> bool:
    """A restored failure remains a failure, never a cache of passes."""
    from tools import gate_result_cache

    slot = _base_observation(gate, ordinal, runtime)
    if slot:
        record = slot.read()
        key = slot.key
    elif (
        key is not None
        and runtime.result_cache is not None
        and not runtime.base_controller
    ):
        record = gate_result_cache.recorded_pass(key, runtime.result_cache)
    else:
        return False
    if record is None:
        return False
    stdout = log_dir / f"gate-{ordinal:03d}.stdout.log"
    logs = gate_logs(gate, stdout)
    if not logs.keys() <= set(record.get("logs", ())):
        return False
    passed = True
    if runtime.observation_commit is not None and runtime.mode is LandingMode.PRESUBMIT:
        from tools.landing_verdicts import restore_unit

        source = record.get("source")
        if (
            not isinstance(source, dict)
            or source.get("commit") != runtime.observation_commit
        ):
            return False
        unit = record.get("result")
        if slot and isinstance(unit, dict):
            passed = not unit.get("failed")
            logs["stderr.log"] = log_dir / f"gate-{ordinal:03d}.stderr.log"
        if not restore_unit(
            unit, gate, runtime.observation_commit, log_dir, ordinal, passed=passed
        ):
            return False
    gate_result_cache.restore_logs(
        record, {**logs, "junit.xml": junit_path(log_dir, ordinal)}
    )
    shown = display(gate.command)
    if passed:
        runtime.passed.append(gate)
        runtime.passed_logs[shown] = stdout
    else:
        failure = CandidateFailure(f"closed base failure: {shown}")
        failure.shown = (shown,)
        runtime.failed.append(failure)
    gate_seconds.append((0.0, shown))
    runtime.ok(f"gate reused {key} from {record['path']}: {shown}")
    return True


def _record_gate_pass(
    key: str | None,
    command: _LocalGateCommand,
    runtime: GateRuntime,
    seconds: float,
    record: Mapping[str, Any],
) -> None:
    """The one write site: a gate that passed in its own run records its key."""
    from tools import gate_result_cache

    if key is None or runtime.result_cache is None:
        return
    stdout = Path(record["stdout_path"])
    unit = stdout.with_name(f"gate-{command.ordinal:03d}.failure-units.json")
    gate_result_cache.record_pass(
        key,
        display(command.gate.command),
        seconds,
        runtime.source_identity(),
        {
            **gate_logs(command.gate, stdout),
            "junit.xml": junit_path(stdout.parent, command.ordinal),
        },
        runtime.result_cache,
        result=json.loads(unit.read_bytes()) if unit.is_file() else None,
    )


def _local_command(
    ordinal: int, gate: SelectedGate, cell: str, *, repo: Path
) -> _LocalGateCommand:
    cmd = gate.command
    argv = ("/bin/sh", "-c", cmd) if isinstance(cmd, str) else tuple(cmd)
    pytest_gate = gate_runs_pytest(gate, repo=repo)
    if pytest_gate and isinstance(cmd, str):
        import shlex

        lexer = shlex.shlex(cmd, posix=True, punctuation_chars=";&|<>()")
        lexer.whitespace_split = True
        words = tuple(lexer)
        if any(word and set(word) <= set(";&|<>()") for word in words) or any(
            character in cmd for character in "$`\n"
        ):
            raise DriverError(
                "pytest gates require a simple argv; shell programs bypass worker allocation"
            )
        argv = words
    assert isinstance(gate.cargo_target_access, CargoTargetAccess)
    return _LocalGateCommand(
        id=f"local.{'always' if gate.concurrent else 'gate'}.{ordinal}",
        family=LOCAL_GATE_FAMILY,
        data={
            "cell": cell,
            "tiers": ["local-integration"],
            "resource_class": gate_resource_class(gate),
            "toolchains": list(gate.toolchains),
            "pytest": pytest_gate,
            "cargo_target_access": gate.cargo_target_access.value,
            # Local always gates keep their unbounded deadline.
            "timeout_budget": "none",
            "timeout_seconds": 0,
        },
        argv=argv,
        gate=gate,
        ordinal=ordinal,
    )


def _run_executor_block(
    gates: list[tuple[int, SelectedGate]],
    runtime: GateRuntime,
    gate_seconds: list[tuple[float, str]],
    host: int,
    *,
    receipt_kind: str | None = None,
    log_dir: Path | None = None,
    collect: bool = False,
) -> None:
    """Run the block through the proof executor; report it in declared order.

    ``log_dir`` holds the block's gate logs; it defaults to the run's
    ``output_dir``. A block that reruns gates passes its own directory: gate
    streams are created exclusively, and a rerun keeps the first run's logs.
    ``collect`` lets every gate finish after a gate fails; the one failure
    raised names each failed gate.
    """
    log_dir = runtime.output_dir if log_dir is None else log_dir
    # A result receipt cannot supply a producer's mutable files.
    keys = {
        ordinal: None if ordinal in runtime.products else _gate_key(gate, runtime)
        for ordinal, gate in gates
    }
    gates = [
        (ordinal, gate)
        for ordinal, gate in gates
        if not _settled_base(ordinal, gate, runtime, gate_seconds, log_dir)
        and not _reuse_result(
            ordinal, gate, keys[ordinal], runtime, gate_seconds, log_dir
        )
    ]
    if not gates:
        return
    from tools.proof_command_argv import pytest_allocation_request
    from tools.proof_plan import _normalized_arch, _normalized_os

    classes: dict[str, int] = {}
    for _ordinal, gate in gates:
        name = gate_resource_class(gate)
        classes[name] = classes.get(name, 0) + 1
    lease = runtime.host_lease
    if lease is not None:
        host = min(host, lease.cpus)
    plan = _local_plan(runtime, classes, host)
    cell = f"{_normalized_os()}-{_normalized_arch()}-local"
    commands = _shared_target_order(
        [
            _local_command(ordinal, gate, cell, repo=runtime.repo)
            for ordinal, gate in gates
        ],
        lambda ordinal, gate: shared_cargo_target(ordinal, gate, runtime),
    )
    outcomes: dict[str, GateOutcome | BaseException] = {}
    receipt_path = (
        runtime.receipt_path
        if receipt_kind is None
        else runtime.receipt_path.with_name(
            f"{runtime.receipt_path.stem}.{receipt_kind}{runtime.receipt_path.suffix}"
        )
    )
    from molt import host_capacity

    # The lease's share admits and sizes the block's gates; its limit, the
    # grant, is each gate's kill limit, fixed for the lease. The block ledger
    # (memory_limits.BlockMemoryLedger) picks the gate to stop. On a farm host
    # with cgroups the kernel stops it, and the ledger records. An integration block holds
    # the whole class: this one sample is its admission.
    if lease is None:
        memory_budget = limit = proof_executor.execution_memory_budget(os.environ)
    else:
        memory_budget, limit = lease.memory_bytes, lease.limit_bytes
    ledger = (
        None
        if limit is None
        else harness_memory_guard.memory_guard.BlockMemoryLedger(
            limit, kernel_held=runtime.lease_cgroup is not None
        )
    )
    cargo_jobs = None
    shares = worker_share = 1
    if lease is not None:
        # One share for each gate that is no pytest session, and one for the
        # sessions together. The executor keeps the first until those gates end.
        fixed = sum(not command.data["pytest"] for command in commands)
        shares = min(plan.executor_max_workers, fixed + (fixed < len(commands)))
        worker_share = max(1, lease.cpus // shares)
        cargo_jobs = cargo_jobs_per_gate(
            lease.cpus,
            min(
                plan.executor_max_workers,
                sum(
                    command.gate.cargo_target_access is not CargoTargetAccess.NONE
                    for command in commands
                ),
            ),
        )

    def command_cpus(command: _LocalGateCommand) -> int:
        """What a gate that is no pytest session takes of the lease."""
        if lease is None:
            return 0
        if command.gate.differential:
            return differential_workers(command.gate, worker_share)
        return worker_share

    def run_command(
        _plan: Any,
        command: _LocalGateCommand,
        cancel: threading.Event,
        allocation: proof_executor.CommandAllocation,
    ) -> dict[str, Any]:
        record: dict[str, Any] = {
            **proof_receipts.command_record(command),
            "started_at": dt.datetime.now(dt.UTC).isoformat(),
            "duration_seconds": 0.0,
            "peak_rss_bytes": None,
            "cache_disposition": "none",
            # The key this run's pass is recorded under (tools/gate_result_cache.py).
            "result_key": keys[command.ordinal],
            "guard_metrics_schema": None,
            "returncode": None,
        }
        if cancel.is_set() or runtime.cancelled():
            return {
                **record,
                "status": "skipped",
                "skip_reason": "executor global stop before launch",
            }
        shown = display(command.gate.command)
        profile = runtime.backend_cargo_profile(command.gate)
        if profile is not None:
            record["backend_cargo_profile"] = profile.value
        # A pytest session's Cargo children admit at their own spawn
        # (guarded_cargo_volumes); the session itself builds nothing.
        paths = (
            runtime.cargo_outputs.get(command.gate.toolchains, ())
            if command.gate.cargo_target_access is CargoTargetAccess.SHARED
            and not command.gate.pytest
            else ()
        )
        required = runtime.capacity_requirements.get(command.gate.toolchains, 0)
        started = time.monotonic()
        attempt_dir = (
            log_dir
            if allocation.attempt == 1
            else log_dir / f"attempt-{allocation.attempt}"
        )
        streams, stream_error = prepare_gate_streams(attempt_dir, command.ordinal)
        record.update(stream_record(streams, stream_error))
        details = gate_details(command.ordinal, command.gate)
        details.update(
            attempt=allocation.attempt,
            directory=os.path.relpath(log_dir, runtime.output_dir),
        )
        launched = False
        try:
            overrides = {
                "MOLT_GUARD_PROFILE_LOG": str(
                    log_dir
                    / f"gate-{command.ordinal:03d}.attempt-{allocation.attempt}.profile.jsonl"
                )
            }
            # Guards nested in the gate (pytest's own outer guard) read this
            # as their tree limit. Under a block ledger the kill limit is the
            # block budget; exporting the declared share stopped a pytest tree
            # at 1.52 of 1.50 GiB on 2026-12-11 (landing d617c908e704).
            if ledger is not None:
                overrides[host_capacity.MEMORY_SLICE_ENV] = str(ledger.budget_kb * 1024)
            elif allocation.memory_bytes is not None:
                overrides[host_capacity.MEMORY_SLICE_ENV] = str(allocation.memory_bytes)
            if command.gate.differential and shares > 1:
                # The harness multiplies this by its own jobs.
                overrides[host_capacity.SHARED_JOBS_ENV] = str(shares)
            environment = runtime.environment_for(command.gate, profile).overlay(
                overrides
            )
            environment = gate_result_environment(
                command.gate,
                environment,
                streams[0] if streams else None,
                workers=worker_share,
                deadline_s=runtime.gate_deadline_s(),
            )
            if command.gate.differential:
                record["differential_jobs"] = int(
                    environment.environment["MOLT_DIFF_MAX_JOBS"]
                )
            if (
                cargo_jobs is not None
                and command.gate.cargo_target_access is not CargoTargetAccess.NONE
            ):
                requested_jobs = environment.environment.get("CARGO_BUILD_JOBS", "")
                if not requested_jobs or (
                    requested_jobs.isdecimal() and int(requested_jobs) > cargo_jobs
                ):
                    environment = environment.overlay(
                        {"CARGO_BUILD_JOBS": str(cargo_jobs)}
                    )
            argv = command.gate.command
            workers = None
            if allocation.pytest_cpus is not None:
                from tools.proof_command_argv import allocated_pytest_argv

                argv, workers = allocated_pytest_argv(
                    command.argv,
                    root=runtime.repo,
                    cpus=allocation.pytest_cpus,
                    environment=environment.environment,
                )
                record["pytest_workers"] = workers
            grant = command.gate.pytest_grant
            if grant is not None and (workers, allocation.memory_bytes) != (
                grant.workers,
                grant.memory_bytes,
            ):
                raise DriverError(
                    f"pytest replay requires {grant}, admitted {workers} workers and {allocation.memory_bytes} bytes"
                )
            argv = _pytest_report_command(
                argv, command.gate, runtime, command.ordinal, attempt_dir
            )
            record["launch_argv"] = (
                list(argv) if not isinstance(argv, str) else ["/bin/sh", "-c", argv]
            )
            before = _admit_gate_launch_capacity(runtime, paths, environment, shown)
            # The declared `-n auto` hides the bound count and grant.
            runtime.progress.emit(
                "gate_started",
                **details,
                launch_argv=record["launch_argv"],
                memory_slice_bytes=allocation.memory_bytes,
            )
            launched = True
            declared = _gate_work_demand(
                command.gate,
                runtime.repo,
                worker_share
                if command.gate.differential
                else record.get("pytest_workers") or 1,
            )
            share = declared.memory_bytes
            lease = None if ledger is None else ledger.lease(command.id, share)
            try:
                outcome = _run_gate_workspace(
                    runtime,
                    command.ordinal,
                    command.gate,
                    argv,
                    replace(environment, memory_lease=lease),
                    lambda: cancel.is_set() or runtime.cancelled(),
                    streams,
                )
            finally:
                if ledger is not None:
                    ledger.release(command.id)
            if lease is not None and lease.peak_kb > lease.share_kb:
                # Not a stop: the declaration is wrong; gate_yield counts these.
                record["share_overrun"] = {
                    "peak_bytes": lease.peak_kb * 1024,
                    "share_bytes": share,
                    "block_budget_bytes": lease.ledger.budget_kb * 1024,
                    "trees": [
                        harness_memory_guard._rss_record_payload(tree)
                        for tree in outcome.guard_result.peak_trees
                    ],
                }
            classified = _classify_gate(
                outcome,
                runtime.toolchain_policies,
                cancel_requested=cancel.is_set() or runtime.cancelled(),
                cargo_target_access=command.gate.cargo_target_access,
                selected=command.gate,
            )
            _observe_attempt(
                runtime,
                command.gate,
                command.ordinal,
                attempt_dir,
                outcome,
                classified,
                pytest_workers=workers,
                memory_bytes=allocation.memory_bytes,
            )
            record["executed_argv"] = list(outcome.guard_result.args)
            record["child_cpu_seconds"] = outcome.guard_result.child_cpu_seconds
            record["duration_seconds"] = round(time.monotonic() - started, 6)
            record["peak_rss_bytes"] = outcome.peak_rss_bytes
            if outcome.build_growth_bytes is not None:
                record["build_growth_bytes"] = outcome.build_growth_bytes
            if command.gate.changed_differential and streams is not None:
                record["compared_programs"] = programs_compared(
                    command.gate, streams[0]
                )
            record["returncode"] = outcome.returncode
            record["dropped_output_bytes"] = outcome.guard_result.dropped_output_bytes
            launched = False
            runtime.progress.emit(
                "gate_finished",
                **details,
                **stream_record(streams, stream_error),
                **classified,
                returncode=record["returncode"],
                duration_seconds=record["duration_seconds"],
                peak_rss_bytes=record["peak_rss_bytes"],
                dropped_output_bytes=record["dropped_output_bytes"],
                descendants_closed=outcome.guard_result.descendants_closed,
            )
            if paths:
                runtime.observe_capacity(
                    paths,
                    required_bytes=required,
                    phase="after",
                    gate=shown,
                    before=before,
                )
        except Exception as exc:
            # The runner itself failed, not the gate: stop the block, and keep
            # this record (its streams and duration) for the receipt; the
            # declared-order report below raises the original error.
            outcomes[command.id] = exc
            from molt.process_spawn import ProcessLaunchError

            return {
                **record,
                "duration_seconds": round(time.monotonic() - started, 6),
                "status": "failure",
                "returncode": 2,
                "executor_error": f"{type(exc).__name__}: {exc}",
                "failure_scope": "global",
                "failure_reason": "the gate runner raised",
                **(
                    {"launch_failure": exc.json_payload()}
                    if isinstance(exc, ProcessLaunchError)
                    else {}
                ),
            }
        except BaseException as exc:  # an interrupt stops the block at once
            outcomes[command.id] = exc
            raise
        finally:
            if launched:
                runtime.progress.emit(
                    "gate_finished",
                    **details,
                    **stream_record(streams, stream_error),
                    status="failure",
                    returncode=None,
                    duration_seconds=round(time.monotonic() - started, 6),
                )
        runtime.exit_codes[display(command.gate.command)] = outcome.returncode
        outcomes[command.id] = outcome
        return {**record, **classified}

    runtime.check_source()
    authority = hashlib.sha256(b"molt.local-integration-gates.v2\0")
    authority.update(runtime.policy_text.encode("utf-8"))
    block_started = time.monotonic()
    proof_executor.execute_commands(
        plan,
        commands,
        receipt_path,
        failure_policy=proof_executor.FailurePolicy.COLLECT_INDEPENDENT
        if collect
        else proof_executor.FailurePolicy.CANCEL_REMAINING,
        granted_memory_bytes=memory_budget,
        granted_cpus=None if lease is None else lease.cpus,
        # A block's only command (a rerun alone) takes the whole budget.
        distribute_spare_memory=(
            runtime.mode is LandingMode.POSTSUBMIT or len(commands) == 1
        )
        and not any(command.gate.pytest_grant for command in commands),
        _source_tree_changes=runtime.source_changes,
        toolchain_fingerprints=lambda _policies, _names: dict(runtime.toolchains),
        _authority_sha256=lambda _plan: authority.hexdigest(),
        _source_identity=runtime.source_identity,
        _normalized_os=_normalized_os,
        _normalized_arch=_normalized_arch,
        _required_toolchains=lambda command: command.gate.toolchains,
        _run_command=run_command,
        _cache_disposition=lambda _command: "none",
        _pytest_memory_floor=lambda command: (
            _gate_work_demand(
                command.gate,
                runtime.repo,
                1,
                runtime.observations.get(command.gate),
                class_bytes=memory_budget,
            ).memory_floor_bytes
        ),
        _pytest_worker_bytes=lambda command: pytest_allocation_request(
            command.argv, root=runtime.repo
        )[1],
        _pytest_requested_workers=lambda command: pytest_allocation_request(
            command.argv, root=runtime.repo
        )[2],
        _command_memory_bytes=lambda command: (
            _gate_work_demand(
                command.gate,
                runtime.repo,
                worker_share,
                runtime.observations.get(command.gate),
                class_bytes=memory_budget,
            ).memory_bytes
        ),
        _command_cpus=command_cpus,
    )
    wall = time.monotonic() - block_started
    receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
    records = {record["id"]: record for record in receipt.get("commands", ())}
    for record in records.values():
        record["status"] = GateVerdict.decide(record)
    program_peaks: dict[str, int] = {}
    for command in commands:
        peak = _programs_memory_peak(command.gate, records.get(command.id, {}), runtime)
        if peak is not None:
            program_peaks[command.id] = peak
            records[command.id]["status"] = GateVerdict.REFUSED

    def stopped(where: str) -> DriverError:
        # The runner, not the candidate, stopped the block.
        errors = "; ".join(receipt.get("errors", ()) or ("no reason recorded",))
        return DriverError(
            f"gate block stopped {where}: {errors}; receipt {receipt_path}"
        )

    runner_errors: list[BaseException] = []
    control_failures: list[str] = []
    # Control failures that are only the guard's memory stop with a closed tree.
    memory_stops: list[str] = []
    peaks: dict[int, int] = {}
    # Cancelled gates whose guard closure stayed indeterminate.
    unresolved: list[str] = []
    # Gates that failed for their own reason, in declared order.
    failed: list[str] = []
    for command in commands:
        outcome = outcomes.get(command.id)
        record = records.get(command.id, {})
        verdict: GateVerdict = record.get("status", GateVerdict.REFUSED)
        shown = display(command.gate.command)
        if verdict in (GateVerdict.CANCELLED, GateVerdict.SKIPPED) and not isinstance(
            outcome, BaseException
        ):
            # Only a stop caused elsewhere cancels a gate; it never passed.
            # Its guard's closure verdict is evidence, never the block's.
            cleanup = record.get("cancellation_cleanup")
            runtime.say(
                f"    gate {verdict}: {shown}"
                + (f" (guard cleanup: {cleanup})" if cleanup else "")
            )
            if cleanup:
                unresolved.append(f"{shown}: {cleanup}")
            continue
        if outcome is None:
            control_failures.append(f"before {shown}")
            continue
        elapsed = float(record.get("duration_seconds") or 0.0)
        if isinstance(outcome, BaseException) or outcome.returncode != 0:
            runtime.say(f"    gate: {shown}")
        if isinstance(outcome, GateOutcome) and outcome.returncode != 0:
            sys.stderr.write(gate_failure_report(outcome, record))
            sys.stderr.flush()
        gate_seconds.append((elapsed, shown))
        if isinstance(outcome, BaseException):
            runner_errors.append(outcome)
            continue
        if outcome.guard_result.timed_out:
            runtime.timed_out.add(command.gate)
        # The executor observed the source after every completion; a gate
        # that changed it reports the canonical clean-source refusal.
        if record.get("source_changed") is True:
            runtime.check_source()
        if (
            verdict in (GateVerdict.PASSED, GateVerdict.FAILED)
            and "stdout_path" in record
        ):
            _record_programs_passed_at_one_job(
                runtime, command.gate, Path(record["stdout_path"])
            )
        if verdict in (GateVerdict.REFUSED, GateVerdict.FAILED):
            if verdict is GateVerdict.REFUSED:
                control_failures.append(f"at {shown}: {record.get('failure_reason')}")
                peak = program_peaks.get(command.id) or _closed_memory_peak(
                    outcome, record, command.gate, runtime
                )
                if peak is not None:
                    memory_stops.append(shown)
                    peaks[command.ordinal] = peak
            else:
                failed.append(shown)
            continue
        if verdict is not GateVerdict.PASSED:
            control_failures.append(
                f"at {shown}: {record.get('failure_reason') or verdict}"
            )
            continue
        runtime.passed.append(command.gate)
        if "stdout_path" in record:
            runtime.passed_logs[shown] = Path(record["stdout_path"])
            _record_gate_pass(keys[command.ordinal], command, runtime, elapsed, record)
        runtime.ok(f"gate passed in {elapsed:.1f} s: {shown}")
    if (
        runtime.cancelled()
        and not runner_errors
        and not control_failures
        and all(
            record["status"]
            in (GateVerdict.PASSED, GateVerdict.CANCELLED, GateVerdict.SKIPPED)
            and record.get("cancellation_cleanup") is None
            for record in records.values()
        )
        and all(
            isinstance(outcome, GateOutcome)
            and outcome.guard_result.descendants_closed is True
            for outcome in outcomes.values()
        )
    ):
        _check_cancellation(runtime)
    # The executor names the first gate that failed for its own reason. A
    # partition-scope trigger is the candidate's failure, which the landing
    # queue bisects; a runner or guard fault seen after it is evidence on
    # that failure, never a stop in its place (HF-605).
    trigger = receipt.get("execution", {}).get("failure_trigger")
    if (
        trigger is not None
        and records[trigger["command_id"]]["status"] is GateVerdict.FAILED
    ):
        command = next(
            command for command in commands if command.id == trigger["command_id"]
        )
        outcome = outcomes[command.id]
        record = records[command.id]
        assert isinstance(outcome, GateOutcome)
        failure = gate_failure(
            outcome.returncode,
            float(record.get("duration_seconds") or 0.0),
            display(command.gate.command),
            gate_seconds,
            record,
            outcome,
        )
        if collect:
            failure.shown = (
                failure.shown[0],
                *(name for name in failed if name != failure.shown[0]),
            )
        for evidence in (
            *(f"gate also failed: {name}" for name in failure.shown[1:]),
            *(f"gate block also stopped at {item}" for item in unresolved),
            *(f"gate block also stopped {control}" for control in control_failures),
            *(f"gate runner also failed: {error!r}" for error in runner_errors),
        ):
            runtime.say(f"    {evidence}")
            failure.add_note(evidence)
        if runner_errors:
            failure.guard_errors = tuple(runner_errors)
        failure.clean_closure = not (unresolved or control_failures or runner_errors)
        failure.stop_cleanup_only = bool(unresolved) and not (
            control_failures or runner_errors
        )
        raise failure
    if (
        unresolved
        and not runner_errors
        and not control_failures
        and runtime.cancelled()
    ):
        raise _cancellation(runtime, tuple(unresolved))
    control_failures.extend(f"at {item}" for item in unresolved)
    if runner_errors:
        error = runner_errors[0]
        if len(runner_errors) > 1:
            error.add_note(f"additional gate runner failures: {runner_errors[1:]!r}")
            error.guard_errors = tuple(runner_errors)
        raise error
    if control_failures:
        if len(memory_stops) == len(control_failures) and not unresolved:
            raise GateMemoryPressure(
                stopped("; ".join(control_failures)).args[0], tuple(memory_stops), peaks
            )
        raise stopped("; ".join(control_failures))
    if receipt.get("status") != "success":
        raise stopped("without a classified gate failure")
    runtime.say(
        f"    gate block: {len(commands)} gates in {wall:.1f} s wall through the "
        f"proof executor, at most {plan.executor_max_workers} at once; "
        f"receipt {receipt_path}"
    )

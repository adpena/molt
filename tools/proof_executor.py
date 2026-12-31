from __future__ import annotations

from concurrent.futures import FIRST_COMPLETED, Future, ThreadPoolExecutor, wait
from dataclasses import dataclass, replace
import datetime as dt
from enum import Enum
import heapq
from pathlib import Path
import sys
import threading
import time
from collections.abc import Callable, Iterable, Mapping
from typing import TYPE_CHECKING, Any, Protocol

if TYPE_CHECKING:
    from tools.proof_plan import ToolchainPolicy

from molt.artifact_publication import atomic_write_json
from tools import proof_receipts
from tools.proof_receipts import ReceiptCommand
from molt import host_capacity


@dataclass(frozen=True, slots=True)
class CommandAllocation:
    """Resources reserved from launch through the guard's verdict."""

    pytest_cpus: int | None = None
    attempt: int = 1
    memory_bytes: int | None = None


@dataclass(frozen=True, slots=True)
class EvidenceSnapshot:
    """A command's declared evidence, read after its guard's verdict. The
    first unreadable output stops the read; it fails only a passed command."""

    outputs: list[dict[str, Any]]
    error: str | None


def snapshot_evidence(
    root: Path, command: ReceiptCommand, *, passed: bool
) -> EvidenceSnapshot:
    outputs: list[dict[str, Any]] = []
    for relative in command.evidence_outputs:
        try:
            outputs.append(proof_receipts.snapshot_evidence_output(root, relative))
        except (OSError, ValueError) as exc:
            return EvidenceSnapshot(outputs, str(exc) if passed else None)
    return EvidenceSnapshot(outputs, None)


def record_share_overrun(
    record: dict[str, Any],
    allocation: CommandAllocation | None,
    memory_limit: int | None,
) -> None:
    """Record a peak above the command's declared share. Not a stop: the
    declaration is wrong; gate_yield counts these."""
    share = None if allocation is None else allocation.memory_bytes
    peak = record["peak_rss_bytes"]
    if share is not None and isinstance(peak, int) and peak > share:
        record["share_overrun"] = {
            "peak_bytes": peak,
            "share_bytes": share,
            "block_budget_bytes": memory_limit,
        }


def execution_memory_budget(environ: Mapping[str, str]) -> int | None:
    """One block's memory admission: available memory less the reserve, one
    sample, read when the block starts."""
    capacity = host_capacity.memory_capacity(environ)
    _, available = capacity.bounded_bytes
    if available is None:
        return None
    return max(1, available - host_capacity.headroom_bytes(capacity))


class FailurePolicy(str, Enum):
    """Whether a failed partition leaves independent work useful to its caller."""

    COLLECT_INDEPENDENT = "collect_independent"
    CANCEL_REMAINING = "cancel_remaining"


class ProofPlan(Protocol):
    receipt_schema: str
    executor_max_workers: int
    resource_policies: tuple[Any, ...]
    toolchain_policies: tuple[ToolchainPolicy, ...]


def execute_commands[CommandT: ReceiptCommand](
    plan: ProofPlan,
    commands: Iterable[CommandT],
    receipt_path: Path,
    *,
    failure_policy: FailurePolicy = FailurePolicy.COLLECT_INDEPENDENT,
    granted_cpus: int | None = None,
    granted_memory_bytes: int | None = None,
    distribute_spare_memory: bool = False,
    _source_tree_changes: Callable[[], tuple[str, ...]],
    toolchain_fingerprints: Callable[
        [Iterable[ToolchainPolicy], tuple[str, ...]], dict[str, dict[str, Any]]
    ],
    _authority_sha256: Callable[[ProofPlan], str],
    _source_identity: Callable[[], dict[str, str]],
    _normalized_os: Callable[[], str],
    _normalized_arch: Callable[[], str],
    _required_toolchains: Callable[[CommandT], tuple[str, ...]],
    _run_command: Callable[
        [ProofPlan, CommandT, threading.Event, CommandAllocation],
        dict[str, Any],
    ],
    _cache_disposition: Callable[[CommandT], str],
    _pytest_worker_bytes: Callable[[CommandT], int],
    _pytest_memory_floor: Callable[[CommandT], int] = lambda _command: 0,
    _pytest_requested_workers: Callable[[CommandT], int | None] = lambda _command: None,
    _command_memory_bytes: Callable[[CommandT], int] | None = None,
    _command_cpus: Callable[[CommandT], int] = lambda _command: 0,
) -> int:
    if not isinstance(failure_policy, FailurePolicy):
        raise ValueError("receipt execution requires a typed failure policy")
    command_list = tuple(commands)
    if not command_list:
        raise ValueError("receipt execution requires at least one command")
    initial_changes = _source_tree_changes()
    if initial_changes:
        raise ValueError(
            "executable proof receipts require a clean source tree; commit or "
            "remove every staged, unstaged, and untracked input first: "
            + _describe_source_changes(initial_changes)
        )
    source_identity = _source_identity()
    receipt_path.parent.mkdir(parents=True, exist_ok=True)
    command_ids = [command.id for command in command_list]
    if len(command_ids) != len(set(command_ids)):
        raise ValueError("receipt execution command IDs must be unique")
    command_by_id = {command.id: command for command in command_list}
    command_index = {command.id: index for index, command in enumerate(command_list)}
    resource_limits = {
        policy.name: policy.max_parallel for policy in plan.resource_policies
    }
    unknown_resources = {
        str(command.data["resource_class"])
        for command in command_list
        if str(command.data["resource_class"]) not in resource_limits
    }
    if unknown_resources:
        raise ValueError(
            f"receipt execution has unknown resources {sorted(unknown_resources)!r}"
        )
    if granted_cpus is not None and granted_cpus < 1:
        raise ValueError("proof execution requires a positive CPU grant")
    if granted_memory_bytes is not None and granted_memory_bytes < 1:
        raise ValueError("proof execution requires a positive memory grant")
    available_memory = granted_memory_bytes
    pytest_ids = frozenset(
        command.id for command in command_list if command.data.get("pytest")
    )
    cpu_budget = 0
    if pytest_ids:
        cpu_budget = (
            granted_cpus
            if granted_cpus is not None
            else host_capacity.execution_cpu_count()
        )
    # The CPUs of each gate that is no pytest session.
    fixed_cpus = {
        command.id: _command_cpus(command)
        for command in command_list
        if command.id not in pytest_ids
    }
    allocations: dict[str, CommandAllocation] = {}
    records_by_id: dict[str, dict[str, Any]] = {}
    requested_toolchains = tuple(
        dict.fromkeys(
            name for command in command_list for name in _required_toolchains(command)
        )
    )
    toolchain_error: str | None = None
    try:
        toolchains = toolchain_fingerprints(
            plan.toolchain_policies, requested_toolchains
        )
    except ValueError as exc:
        toolchains = {}
        toolchain_error = str(exc)
    execution: dict[str, Any] = {
        "schema": "molt.proof-plan-dag-executor.v2",
        "max_workers": plan.executor_max_workers,
        "pytest_cpu_budget": cpu_budget,
        "memory_budget_bytes": granted_memory_bytes,
        "resource_limits": resource_limits,
        "declared_timeout_seconds": sum(
            int(command.data["timeout_seconds"]) for command in command_list
        ),
        "scheduled_commands": 0,
        "peak_active_commands": 0,
        "peak_active_by_resource": {name: 0 for name in sorted(resource_limits)},
        "global_stop_triggered": False,
        "global_stop_reasons": [],
        "failure_policy": failure_policy.value,
        "failure_trigger": None,
        "source_observation_boundaries": "before-scheduling-and-after-partition",
    }
    receipt_errors: list[str] = []
    receipt = proof_receipts.new_receipt(
        schema=plan.receipt_schema,
        authority_sha256=_authority_sha256(plan),
        source_identity=source_identity,
        family=command_list[0].family,
        environment={
            "os": _normalized_os(),
            "arch": _normalized_arch(),
            "python": f"{sys.version_info.major}.{sys.version_info.minor}",
        },
        toolchains=toolchains,
        execution=execution,
        status="failure" if toolchain_error else "running",
    )
    if toolchain_error:
        receipt_errors.append(toolchain_error)
        receipt["errors"] = receipt_errors
    atomic_write_json(receipt_path, receipt, indent=2, sort_keys=True)
    if toolchain_error:
        print(
            f"proof-plan: family={receipt['family']} stage=toolchain-preflight "
            f"executed=0 error={toolchain_error}; receipt={receipt_path}",
            file=sys.stderr,
        )
        return 2
    scheduler_started = time.monotonic()
    pending_ids = set(command_ids)
    dependents: dict[str, list[str]] = {command_id: [] for command_id in command_ids}
    remaining_dependencies: dict[str, int] = {}
    for command in command_list:
        included_dependencies = tuple(
            dependency
            for dependency in command.dependencies
            if dependency in command_by_id
        )
        remaining_dependencies[command.id] = len(included_dependencies)
        for dependency in included_dependencies:
            dependents[dependency].append(command.id)
    ready_by_resource: dict[str, list[tuple[int, str]]] = {
        name: [] for name in resource_limits
    }
    for command in command_list:
        if remaining_dependencies[command.id] == 0:
            resource = str(command.data["resource_class"])
            heapq.heappush(
                ready_by_resource[resource], (command_index[command.id], command.id)
            )
    active_by_resource = {name: 0 for name in resource_limits}
    active: dict[Future[dict[str, Any]], CommandT] = {}

    def reserved_cpus() -> int:
        """What the unfinished gates that are no sessions keep from the sessions.

        One place stays for a session, so at most the widest others count.
        """
        live = pending_ids | {command.id for command in active.values()}
        widths = sorted(
            (cpus for name, cpus in fixed_cpus.items() if name in live), reverse=True
        )
        kept = sum(widths[: plan.executor_max_workers - 1])
        return min(kept, max(0, cpu_budget - 1))

    reserved = reserved_cpus()
    available_cpus = cpu_budget - reserved
    cancel_event = threading.Event()
    custody_errors: list[Exception] = []
    failed = False
    global_stop = False

    def record_error(message: str) -> None:
        receipt_errors.append(message)
        receipt["errors"] = receipt_errors

    def stop_all(message: str) -> None:
        nonlocal failed, global_stop
        failed = global_stop = True
        cancel_event.set()
        receipt["status"] = "failure"
        execution["global_stop_triggered"] = True
        execution["global_stop_reasons"].append(message)
        record_error(message)

    def source_change() -> str | None:
        try:
            changes = _source_tree_changes()
            if changes:
                return "source tree changed or is dirty: " + _describe_source_changes(
                    changes
                )
            if _source_identity() != source_identity:
                return "candidate HEAD or tree identity changed"
        except Exception as exc:
            return f"candidate source identity unavailable: {exc}"
        return None

    def skipped_record(command: CommandT, reason: str) -> dict[str, Any]:
        return {
            **proof_receipts.command_record(command),
            "started_at": None,
            "duration_seconds": 0.0,
            "peak_rss_bytes": None,
            "cache_disposition": _cache_disposition(command),
            "status": "skipped",
            "returncode": None,
            "guard_metrics_schema": None,
            "skip_reason": reason,
        }

    def block_dependents(failed_id: str) -> None:
        blocked = list(dependents[failed_id])
        visited: set[str] = set()
        while blocked:
            dependent = blocked.pop()
            if dependent in visited:
                continue
            visited.add(dependent)
            blocked.extend(dependents[dependent])
            if dependent in pending_ids:
                pending_ids.remove(dependent)
                records_by_id[dependent] = skipped_record(
                    command_by_id[dependent], "required dependency failed"
                )
            record = records_by_id.get(dependent)
            if record is not None and record.get("status") == "skipped":
                causes = set(record.get("blocked_by", ())) | {failed_id}
                record["blocked_by"] = sorted(causes, key=command_index.__getitem__)

    def refresh_receipt() -> None:
        ordered_records = [
            records_by_id[command.id]
            for command in command_list
            if command.id in records_by_id
        ]
        receipt["commands"] = ordered_records
        receipt["executed_partitions"] = [
            command.id
            for command in command_list
            if records_by_id.get(command.id, {}).get("status") == "success"
        ]
        execution["duration_seconds"] = round(time.monotonic() - scheduler_started, 6)
        try:
            atomic_write_json(receipt_path, receipt, indent=2, sort_keys=True)
        except BaseException as publication_error:
            if custody_errors:
                publication_error.guard_errors = tuple(custody_errors)
                publication_error.add_note(
                    "receipt publication failed with retained guard custody"
                )
            raise

    def run_command(command: CommandT, allocation: CommandAllocation) -> dict[str, Any]:
        from molt.process_spawn import ProcessLaunchError
        from tools.ci_triage import (
            InfrastructureClassification,
            classify_infrastructure_failure,
        )

        attempts: list[dict[str, Any]] = []
        for attempt in (1, 2):
            attempt_started = time.monotonic()
            attempt_started_at = dt.datetime.now(dt.UTC).isoformat()
            try:
                record = _run_command(
                    plan, command, cancel_event, replace(allocation, attempt=attempt)
                )
            except ProcessLaunchError as exc:
                record = {
                    **proof_receipts.command_record(command),
                    "status": "failure",
                    "returncode": 2,
                    "duration_seconds": round(time.monotonic() - attempt_started, 6),
                    "child_cpu_seconds": None,
                    "peak_rss_bytes": None,
                    "started_at": attempt_started_at,
                    "failure_scope": "global",
                    "failure_reason": str(exc),
                    "launch_failure": exc.json_payload(),
                }
            attempts.append(record)
            classification = classify_infrastructure_failure(record)
            if (
                attempt == 2
                or classification is InfrastructureClassification.NOT_RETRYABLE
                or cancel_event.is_set()
            ):
                break
            changed = source_change()
            if changed is not None:
                record = {
                    **record,
                    "failure_scope": "global",
                    "failure_reason": changed,
                }
                break
        if len(attempts) == 2:
            record = {
                **record,
                "attempts": attempts,
                "infrastructure_retry": InfrastructureClassification.LAUNCH_RESOURCE.value,
                "duration_seconds": sum(
                    float(item.get("duration_seconds") or 0.0) for item in attempts
                ),
            }
        return record

    with ThreadPoolExecutor(
        max_workers=plan.executor_max_workers,
        thread_name_prefix="proof-plan",
    ) as executor:
        try:
            while pending_ids or active:
                if not global_stop:
                    changed = source_change()
                    if changed is not None:
                        stop_all(f"{changed} before executable scheduling wave")
                    waiting: set[str] = set()
                    while not global_stop and len(active) < plan.executor_max_workers:
                        available_resources = tuple(
                            resource
                            for resource, ready in ready_by_resource.items()
                            if ready
                            and resource not in waiting
                            and active_by_resource[resource] < resource_limits[resource]
                            and (available_cpus or ready[0][1] not in pytest_ids)
                        )
                        if not available_resources or available_memory == 0:
                            break
                        resource = min(
                            available_resources,
                            key=lambda name: ready_by_resource[name][0][0],
                        )
                        _, command_id = ready_by_resource[resource][0]
                        if command_id not in pending_ids:
                            heapq.heappop(ready_by_resource[resource])
                            continue
                        command = command_by_id[command_id]
                        cpus = None
                        if command_id in pytest_ids:
                            # Share with gates that can launch now. A selected
                            # gate waiting on a producer uses no CPU.
                            slots = min(
                                available_cpus,
                                plan.executor_max_workers - len(active),
                                sum(
                                    min(
                                        resource_limits[name]
                                        - active_by_resource[name],
                                        sum(
                                            item in pytest_ids
                                            for _, item in ready_by_resource[name]
                                        ),
                                    )
                                    for name in available_resources
                                ),
                            )
                            cpus = (available_cpus + slots - 1) // slots
                        memory_bytes = None
                        if available_memory is not None and cpus is not None:
                            # The worker estimate is the admission demand.
                            # Each resource class offers only its first ready
                            # command. One that does not fit waits, and its
                            # class launches nothing more until a running
                            # command ends, so no command of its own class
                            # passes it. The first ready command of another
                            # class may pass it if that command fits; the
                            # block's work is finite, so the wait ends.
                            worker_bytes = _pytest_worker_bytes(command)
                            floor = _pytest_memory_floor(command)
                            if distribute_spare_memory:
                                # A compiler tree's floor can exclude a ready
                                # peer before either pytest process starts.
                                slots = min(
                                    slots,
                                    max(
                                        1, available_memory // max(worker_bytes, floor)
                                    ),
                                )
                                cpus = min(
                                    (available_cpus + slots - 1) // slots,
                                    max(1, available_memory // slots // worker_bytes),
                                )
                            elif (fit := available_memory // worker_bytes) >= 2:
                                # Two or more workers now beat a wait for the
                                # whole CPU share's memory, which can exceed
                                # the block (24 CPUs at 2.5 GiB is 60 GiB of
                                # 21 GiB): on 2026-12-13 ready sessions waited
                                # 795 s for an empty block. One worker still
                                # waits (2026-12-08, gate-028 ran at -n 1).
                                cpus = min(cpus, fit)
                            requested = _pytest_requested_workers(command)
                            if requested is not None:
                                # `-n N` runs at most N workers; `-n 0` one.
                                cpus = min(cpus, max(1, requested))
                            demand = max(worker_bytes * cpus, floor)
                            if demand > available_memory:
                                if active:
                                    waiting.add(resource)
                                    continue
                                # The first ready command is alone. Its workers
                                # must fit here: nested guards see the whole block.
                                cpus = available_memory // worker_bytes
                                if not cpus or floor > available_memory:
                                    stop_all(
                                        f"{command.id} needs {max(worker_bytes, floor)} "
                                        f"bytes for one worker, grant is {available_memory}"
                                    )
                                    break
                                demand = max(worker_bytes * cpus, floor)
                            memory_bytes = demand
                        if (
                            available_memory is not None
                            and memory_bytes is None
                            and cpus is None
                            and _command_memory_bytes is not None
                            and not distribute_spare_memory
                        ):
                            # A non-pytest gate reserves its declared demand,
                            # not a share of every byte the block has left.
                            demand = _command_memory_bytes(command)
                            if demand > available_memory and active:
                                waiting.add(resource)
                                continue
                            memory_bytes = min(demand, available_memory)
                        if available_memory is not None and (
                            memory_bytes is None or distribute_spare_memory
                        ):
                            # Divide the remaining budget among eligible gates.
                            # Postsubmit can use spare capacity for compilers
                            # that pytest launches inside its process tree.
                            ready_slots = sum(
                                min(
                                    len(ready_by_resource[name]),
                                    resource_limits[name] - active_by_resource[name],
                                )
                                for name in available_resources
                            )
                            slots = min(
                                plan.executor_max_workers - len(active), ready_slots
                            )
                            memory_bytes = max(
                                memory_bytes or 1, available_memory // slots
                            )
                        heapq.heappop(ready_by_resource[resource])
                        pending_ids.remove(command.id)
                        allocation = CommandAllocation(
                            pytest_cpus=cpus,
                            memory_bytes=memory_bytes,
                        )
                        if available_memory is not None and memory_bytes is not None:
                            available_memory -= memory_bytes
                        if cpus is not None:
                            available_cpus -= cpus
                        allocations[command.id] = allocation
                        future = executor.submit(run_command, command, allocation)
                        active[future] = command
                        active_by_resource[resource] += 1
                        execution["scheduled_commands"] = (
                            int(execution["scheduled_commands"]) + 1
                        )
                        execution["peak_active_commands"] = max(
                            int(execution["peak_active_commands"]), len(active)
                        )
                        peaks: dict[str, int] = execution["peak_active_by_resource"]
                        peaks[resource] = max(
                            peaks[resource], active_by_resource[resource]
                        )

                if not active:
                    if pending_ids and not global_stop:
                        blocked = ", ".join(
                            command.id
                            for command in command_list
                            if command.id in pending_ids
                        )
                        stop_all(f"executor dependency deadlock: {blocked}")
                    break

                completed, _ = wait(tuple(active), return_when=FIRST_COMPLETED)
                for future in sorted(
                    completed, key=lambda item: command_index[active[item].id]
                ):
                    command = active[future]
                    try:
                        record = future.result()
                    except Exception as exc:
                        record = {
                            **proof_receipts.command_record(command),
                            "started_at": dt.datetime.now(dt.UTC).isoformat(),
                            "duration_seconds": None,
                            "peak_rss_bytes": None,
                            "cache_disposition": _cache_disposition(command),
                            "status": "failure",
                            "returncode": 2,
                            "guard_metrics_schema": None,
                            "executor_error": f"{type(exc).__name__}: {exc}",
                            "failure_scope": "global",
                            "failure_reason": "the executor raised before a verdict",
                        }
                        if getattr(exc, "guard_command", None) is not None:
                            custody_errors.append(exc)
                            record = getattr(exc, "proof_record", record)
                    records_by_id[command.id] = record
                    allocation = allocations.pop(command.id)
                    record["pytest_cpu_share"] = allocation.pytest_cpus
                    record["memory_slice_bytes"] = allocation.memory_bytes
                    if (
                        available_memory is not None
                        and allocation.memory_bytes is not None
                    ):
                        available_memory += allocation.memory_bytes
                    if allocation.pytest_cpus is not None:
                        available_cpus += allocation.pytest_cpus
                    active.pop(future)
                    resource = str(command.data["resource_class"])
                    active_by_resource[resource] -= 1
                    changed = source_change()
                    if changed is not None:
                        record["status"] = "failure"
                        record["returncode"] = 2
                        record["source_changed"] = True
                        record["failure_scope"] = "global"
                        record["failure_reason"] = changed
                    if record["status"] == "success":
                        for dependent in dependents[command.id]:
                            if dependent not in pending_ids:
                                continue
                            remaining_dependencies[dependent] -= 1
                            if remaining_dependencies[dependent] == 0:
                                dependent_command = command_by_id[dependent]
                                dependent_resource = str(
                                    dependent_command.data["resource_class"]
                                )
                                heapq.heappush(
                                    ready_by_resource[dependent_resource],
                                    (command_index[dependent], dependent),
                                )
                    else:
                        failed = True
                        actual_failure = record["status"] not in {
                            "success",
                            "cancelled",
                            "skipped",
                        }
                        if actual_failure and execution["failure_trigger"] is None:
                            execution["failure_trigger"] = {
                                "command_id": command.id,
                                "failure_scope": record.get("failure_scope")
                                or "global",
                                "reason": record.get("failure_reason")
                                or f"exit {record.get('returncode')}",
                            }
                        block_dependents(command.id)
                        if (
                            record.get("failure_scope") != "partition"
                            or (
                                failure_policy is FailurePolicy.CANCEL_REMAINING
                                and actual_failure
                            )
                        ) and not global_stop:
                            stop_all(
                                f"{command.id}: {record.get('failure_reason') or 'unclassified command failure'}"
                            )
                    # A finished gate's CPUs go to the sessions that start later.
                    kept = reserved_cpus()
                    available_cpus += reserved - kept
                    reserved = kept
                    receipt["status"] = "failure" if failed else "running"
                    refresh_receipt()
        except BaseException as interruption:
            # Set the guard-owned cancellation signal before ThreadPoolExecutor
            # joins active workers. An operator interrupt must not wait on an
            # unrelated command's full deadline or become an ordinary failure.
            stop_all("executor interrupted by operator or control-plane exception")
            executor.shutdown(wait=True, cancel_futures=True)
            for future, command in sorted(
                active.items(), key=lambda item: command_index[item[1].id]
            ):
                try:
                    record = future.result()
                except BaseException as exc:
                    record = {
                        **proof_receipts.command_record(command),
                        "started_at": None,
                        "duration_seconds": None,
                        "peak_rss_bytes": None,
                        "cache_disposition": _cache_disposition(command),
                        "status": "cancelled" if future.cancelled() else "failure",
                        "returncode": 130,
                        "guard_metrics_schema": None,
                        "executor_error": type(exc).__name__,
                        "failure_scope": "global",
                        "failure_reason": "executor interrupted before classified outcome",
                    }
                    if getattr(exc, "guard_command", None) is not None:
                        custody_errors.append(exc)
                        record = getattr(exc, "proof_record", record)
                records_by_id[command.id] = record
            for command in command_list:
                if command.id in pending_ids:
                    records_by_id[command.id] = skipped_record(
                        command, "executor global stop"
                    )
            execution["completed_commands"] = len(records_by_id)
            execution["cancelled_commands"] = sum(
                record["status"] == "cancelled" for record in records_by_id.values()
            )
            execution["skipped_commands"] = sum(
                record["status"] == "skipped" for record in records_by_id.values()
            )
            refresh_receipt()
            if custody_errors:
                interruption.guard_errors = tuple(custody_errors)
                interruption.add_note(
                    f"unresolved guard custody; inspect {receipt_path}"
                )
            raise

    for command in command_list:
        if command.id in pending_ids:
            records_by_id[command.id] = skipped_record(command, "executor global stop")

    failures = [
        records_by_id[command.id]
        for command in command_list
        if command.id in records_by_id
        and records_by_id[command.id]["status"]
        not in {"success", "cancelled", "skipped"}
    ]
    if failures or failed:
        receipt["status"] = "failure"
        trigger = execution["failure_trigger"]
        if failure_policy is FailurePolicy.CANCEL_REMAINING and trigger is not None:
            # A lower declared ordinal may fail while cancellation drains it.
            # Keep that outcome, without replacing the failure that stopped work.
            returncode = int(
                records_by_id[trigger["command_id"]].get("returncode") or 2
            )
        else:
            returncode = int(failures[0].get("returncode") or 2) if failures else 2
    else:
        receipt["status"] = "success"
        returncode = 0
    execution["completed_commands"] = len(records_by_id)
    execution["cancelled_commands"] = sum(
        record["status"] == "cancelled" for record in records_by_id.values()
    )
    execution["skipped_commands"] = sum(
        record["status"] == "skipped" for record in records_by_id.values()
    )
    refresh_receipt()
    if receipt["status"] == "failure":
        # The receipt holds the evidence; the log must still say what failed
        # and why, or every failure costs an artifact download.
        for record in failures:
            reason = record.get("failure_reason") or (
                f"exit {record.get('returncode')}"
            )
            if record.get("executor_error"):
                reason = f"{reason}: {record['executor_error']}"
            print(f"proof-plan: failed {record['id']}: {reason}", file=sys.stderr)
        outcome = (
            f"failed={len(failures)}"
            if failures
            else f"stopped={'; '.join(execution['global_stop_reasons']) or 'execution incomplete'} "
            f"cancelled={execution['cancelled_commands']} skipped={execution['skipped_commands']}"
        )
        print(
            f"proof-plan: family={receipt['family']} status=failure "
            f"{outcome}; receipt={receipt_path}",
            file=sys.stderr,
        )
    if custody_errors:
        raise ExceptionGroup(
            f"proof executor retained unresolved guard custody; inspect {receipt_path}",
            custody_errors,
        )
    return returncode


def _describe_source_changes(changes: tuple[str, ...], limit: int = 8) -> str:
    """Name the Git status entries behind a dirty-tree verdict, bounded."""

    shown = ", ".join(changes[:limit])
    hidden = len(changes) - limit
    return shown + (f", and {hidden} more" if hidden > 0 else "")

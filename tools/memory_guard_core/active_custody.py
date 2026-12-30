"""Guard-marker identity, publication, reconciliation and retirement.

``active/`` holds the markers of unresolved custody: a guard that may still
run, a child or process group that may still live, or a scratch lease whose
payload a process may still use. A marker leaves ``active/`` only after its
whole custody is resolved. It then moves to durable ``retired/<pid>/``
history. Every reader of ``active/`` costs O(live custody), and a reader of
history lists only the pids it asks about, never O(history): on 2026-11-14 a
flat ``retired/`` of 108,832 records cost every guarded spawn 0.2-0.6 s.

This module observes custody evidence; it has no process actuation
capability. Process identity is (pid, birth). A pid that a complete native
snapshot does not hold is dead, whatever its recorded birth. A pid that now
names another birth was reused, and its recorded process group closed before
the reuse: a kernel never gives a new process a pid that still names a live
group. A recorded orphaned group carries no leader birth, so a process that now
holds the group's pid proves the group closed only when it was born after the
record's last update. A pid that is present without two comparable births is
ambiguous. Neither a path, a timestamp, nor a parent's watched-PID list
establishes process identity. Unreadable and ambiguous records stay protective, and the
reconciliation report names each one with the command that resolves it.

Records cross no durability barrier (HF-382). A process crash loses no
page-cache write, so a dead producer's last record is complete. An OS crash
kills every process a record names; it can leave a record absent, at an older
generation, or (where a filesystem persists a rename before its data) empty.
An absent record protects nothing that still runs. An older one is judged by
the same snapshot rules as any record. An empty one is unreadable: it stays
protective until an operator releases it with the named command.
"""

from __future__ import annotations

from collections.abc import Callable, Collection, Generator, Mapping
from contextlib import closing, contextmanager
from dataclasses import asdict, dataclass, replace
from datetime import datetime
import os
from pathlib import Path
import re
import stat
import time
from typing import Protocol

from molt import temporary_artifacts as _scratch
from molt.exact_json import encode_exact, loads_exact, read_exact, write_exact
from molt.file_locks import (
    _acquire_file_lock,
    _file_lock_owned_operation,
    _release_file_lock,
    _try_acquire_file_lock,
)
from molt.file_publication import (
    PublicationDurability,
    atomic_write_bytes,
    canonical_file_leaf,
    namespace_move_exclusive,
    metadata_is_link_like,
    staged_file_destination_key,
    staging_destination_key,
)
from molt.memory_guard_paths import (
    KEYED_ACTIVE_DIRNAME,
    retired_guard_marker_dir,
    retired_guard_marker_pid_dir,
)
from molt.toolchain_identity import (
    StableRegularFileIdentity,
    capture_stable_regular_file,
)
from tools.memory_guard_core.common import utc_timestamp


ACTIVE_GUARD_MARKER_SCHEMA_VERSION = 2
TERMINAL_GUARD_STATUSES = frozenset(
    {"completed", "finalizer_completed", "custody_reconciled"}
)
_STATUSES = TERMINAL_GUARD_STATUSES | {
    "guard_starting",
    "launch_prepared",
    "spawn_pending",
    "spawn_failed",
    "child_running",
    "child_running_telemetry_degraded",
    "guard_exception",
    "cancellation_terminating",
    "timeout_terminating",
    "rss_limit_terminating",
    "guard_signal_terminating",
    "windows_job_draining",
    "finalizer_cleanup",
}
# "failed" records that the child launch raised: no child process exists.
_LAUNCH_STATES = ("not_started", "pending", "recorded", "failed")
_MARKER_NAME = re.compile(r"guard-([1-9][0-9]*)-([0-9a-f]{32})\.json")
_LOCK_NAME = re.compile(r"guard-[1-9][0-9]*-[0-9a-f]{32}\.lock")
_MAX_MARKER_BYTES = 16 * 1024 * 1024
# An exiting guard sweeps active/ when it holds this many more markers than
# twice what the previous sweep left there. The gate grows with the records
# that stay (live guards), so a session's sweeps cost O(records) in total.
AUTO_SWEEP_GROWTH = 16
# Above this many markers, active/ still holds history from before markers
# retired. A guard never sweeps it; the operator migrates it once.
AUTO_SWEEP_LIMIT = 1024
_SWEEP_RECEIPT = "sweep.json"
# Every record here is judged by the liveness it names (module docstring).
_RECORDS = PublicationDurability.RECONSTRUCTIBLE
_SWEEP_LOCK = "sweep.lock"
RECONCILED_REASON = "recorded_custody_absent_or_reused"
OPERATOR_REASON = "operator_attested"
# No live process is observed, but the evidence cannot prove closure.
OPERATOR_RESOLVABLE_REASONS = frozenset(
    {
        "child_launch_identity_unpublished",
        "guard_process_identity_unavailable",
        "child_process_identity_unavailable",
    }
)
CUSTODY_COMMAND = "python tools/memory_guard_custody.py"


class ActiveCustodyError(ValueError):
    """Custody cannot be established; no reconciliation may proceed."""


class ProcessSampleView(Protocol):
    """The read-only identity fields of one native process-table row."""

    @property
    def pid(self) -> int: ...

    @property
    def pgid(self) -> int | None: ...

    @property
    def started_at_ns(self) -> int | None: ...

    @property
    def elapsed_sec(self) -> int | None: ...


@dataclass(frozen=True, slots=True)
class MarkerProcessIdentity:
    pid: int
    started_at_ns: int | None
    pgid: int | None = None


@dataclass(frozen=True, slots=True)
class MarkerArtifactScope:
    """The source owner and finite resource coordinates of one invocation.

    Version-2 records predating this field still name their source through
    ``path`` and their working directory through ``cwd``. An empty ``paths``
    tuple explicitly leaves only owner-scoped conservative protection.
    """

    checkout: Path | None = None
    paths: tuple[Path, ...] = ()

    def to_dict(self) -> dict[str, object]:
        if self.checkout is None:
            raise ActiveCustodyError("artifact_scope_requires_checkout")
        return {
            "checkout": str(self.checkout),
            "paths": [str(path) for path in self.paths],
        }


def command_artifact_scope(
    checkout: Path,
    command: Collection[str],
    environment: Mapping[str, str],
    *,
    cwd: Path,
    outputs: Collection[Path] = (),
) -> MarkerArtifactScope:
    """Capture declared resources before launch without materializing state."""
    from molt.checkout_state import checkout_state_command_roots
    from molt.dx import project_cargo_target_dir, scratch_root
    from molt.cargo_execution_policy import cargo_output_paths, is_cargo_command

    checkout, cwd = checkout.resolve(), cwd.resolve()
    paths = [
        cwd,
        *(
            path
            for path, _ in checkout_state_command_roots(
                checkout, environment, tuple(command), cwd=cwd
            )
        ),
        scratch_root(checkout, environment),
        *outputs,
    ]
    if not environment.get("CARGO_TARGET_DIR", "").strip():
        paths.append(project_cargo_target_dir(checkout, environment))
    # The state-use projection retains managed scratch ancestors. Keep exact
    # declarations too: explicit operator scratch may predate that layout.
    for key in (
        "TMPDIR",
        "TMP",
        "TEMP",
        "MOLT_DIFF_ROOT",
        "MOLT_DIFF_TMPDIR",
        "MOLT_PROOF_SCRATCH_ROOT",
        "MOLT_GUARD_SCRATCH_ROOT",
        "MOLT_MEMORY_GUARD_STATE_ROOT",
        "CARGO_BUILD_BUILD_DIR",
        "MOLT_TARGET_ROOT",
    ):
        if raw := environment.get(key, "").strip():
            paths.append(cwd / Path(raw).expanduser())
    if is_cargo_command(tuple(command)):
        paths.extend(cargo_output_paths(tuple(command), cwd=cwd, env=environment))
    return MarkerArtifactScope(
        checkout, tuple(dict.fromkeys(path.resolve(strict=False) for path in paths))
    )


def _artifact_path(value: object) -> Path:
    if not isinstance(value, str) or not value or not Path(value).is_absolute():
        raise ActiveCustodyError("artifact_coordinate_invalid")
    return Path(value)


def _artifact_scope(payload: Mapping[str, object]) -> MarkerArtifactScope:
    value = payload.get("artifact_scope")
    if "artifact_scope" in payload:
        if not isinstance(value, dict) or set(value) != {"checkout", "paths"}:
            raise ActiveCustodyError("artifact_scope_invalid")
        paths = value["paths"]
        if not isinstance(paths, list):
            raise ActiveCustodyError("artifact_coordinates_invalid")
        checkout = _artifact_path(value["checkout"])
        coordinates = tuple(_artifact_path(path) for path in paths)
    else:
        # Read the coordinates already published by older guards. Do not
        # interpret arbitrary command arguments as paths or invent a session.
        checkout = None
        publisher = payload.get("path")
        if isinstance(publisher, str):
            path = Path(publisher)
            if path.is_absolute() and path.parts[-2:] == ("tools", "memory_guard.py"):
                checkout = path.parent.parent
        cwd = payload.get("cwd")
        coordinates = (
            (Path(cwd),) if isinstance(cwd, str) and Path(cwd).is_absolute() else ()
        )
    scratch = payload.get("temporary_artifacts")
    if isinstance(scratch, dict) and isinstance(scratch.get("target"), str):
        coordinates += (_artifact_path(scratch["target"]),)
    return MarkerArtifactScope(checkout, tuple(dict.fromkeys(coordinates)))


@dataclass(frozen=True, slots=True)
class MarkerRecord:
    path: Path
    identity: StableRegularFileIdentity | None = None
    payload: dict[str, object] | None = None
    # A validated publisher identity can survive an invalid custody body. It
    # binds observation to a process lifetime, never authorizes retirement.
    guard: MarkerProcessIdentity | None = None
    child: MarkerProcessIdentity | None = None
    error: str | None = None
    # Process groups the producer found outliving its child.
    orphaned_groups: tuple[int, ...] = ()
    # The producer's closure verdict; None in records written before it.
    descendants_closed: bool | None = None
    artifact_scope: MarkerArtifactScope = MarkerArtifactScope()

    @property
    def status(self) -> str | None:
        value = None if self.payload is None else self.payload.get("status")
        return value if isinstance(value, str) else None

    @property
    def closure_proven(self) -> bool:
        """The producer proved that no descendant outlives its run.

        A record written before ``descendants_closed`` existed proves it only
        when it lists no orphaned process group.
        """
        if self.descendants_closed is not None:
            return self.descendants_closed
        return not self.orphaned_groups

    @property
    def terminal(self) -> bool:
        """The producer or a reconciliation receipt closed this record.

        A producer publishes ``completed`` or ``finalizer_completed`` only
        after it reaped its child, so births do not decide its own claim; a
        fast child often exits before its birth can be read. The status closes
        the record only with proven descendant closure: otherwise orphaned
        processes may still run beside its artifacts, and the record stays
        unresolved until ``observe_custody`` sees every recorded group empty.
        A launch that never published its outcome is never closed by status.
        """
        if self.error is not None or self.status not in TERMINAL_GUARD_STATUSES:
            return False
        assert self.payload is not None
        if self.status == "custody_reconciled":
            return True
        return (
            self.payload.get("child_launch_state") != "pending" and self.closure_proven
        )

    @property
    def accepts_inherited_guard(self) -> bool:
        """A child may start before its producer publishes the child birth.

        This admits the launch token during that window; it is distinct from
        the stronger evidence required to release artifact protection.
        """
        return self.error is None and self.status not in TERMINAL_GUARD_STATUSES | {
            "finalizer_cleanup",
            "guard_exception",
            "spawn_failed",
        }


@dataclass(frozen=True, slots=True)
class ProcessCustodyEvidence:
    role: str
    pid: int
    expected_started_at_ns: int | None
    observed_started_at_ns: int | None
    state: str


@dataclass(frozen=True, slots=True)
class CustodyObservation:
    """One snapshot's verdict on a record's processes.

    ``state`` is "closed" (every recorded process and the child's group are
    gone), "live" (one is observed), or "ambiguous" (none is observed live,
    but the evidence cannot prove closure).
    """

    state: str
    reason: str
    evidence: tuple[ProcessCustodyEvidence, ...]
    # Recorded process groups that hold no member in the snapshot.
    empty_groups: tuple[int, ...] = ()


@dataclass(frozen=True, slots=True)
class ReconciliationDecision:
    marker: str
    disposition: str
    reason: str
    previous_status: str | None
    evidence: tuple[ProcessCustodyEvidence, ...] = ()
    empty_process_groups: tuple[int, ...] = ()
    applied: bool = False
    scratch: Mapping[str, object] | None = None
    retired_to: str | None = None
    # Why a resolved record stays in active/, when it does.
    retirement: str | None = None

    @property
    def operator_resolvable(self) -> bool:
        return self.disposition == "preserve" and (
            self.reason in OPERATOR_RESOLVABLE_REASONS
            or self.reason.startswith("marker_invalid: ")
        )


@dataclass(frozen=True, slots=True)
class ReconciliationReport:
    active_dir: str
    snapshot_processes: int
    apply: bool
    decisions: tuple[ReconciliationDecision, ...]
    removed_locks: int = 0
    scratch_retention: tuple[Mapping[str, object], ...] = ()
    stages: tuple[PublicationStageDecision, ...] = ()

    @property
    def terminalized(self) -> int:
        return sum(
            item.applied and item.disposition == "terminalize"
            for item in self.decisions
        )

    @property
    def retired(self) -> int:
        return sum(item.retired_to is not None for item in self.decisions)

    @property
    def preserved(self) -> int:
        return sum(item.disposition == "preserve" for item in self.decisions)

    @property
    def remaining(self) -> int:
        """Records this pass left in active/."""
        return sum(item.retired_to is None for item in self.decisions)

    @property
    def stages_removed(self) -> int:
        return sum(stage.removed for stage in self.stages)

    @property
    def stages_remaining(self) -> int:
        return sum(not stage.removed for stage in self.stages)

    def next_steps(self) -> list[str]:
        """Name each record only an operator can resolve, with the command."""
        steps = []
        for item in self.decisions:
            if not item.operator_resolvable:
                continue
            steps.append(
                f"{item.marker}: {item.reason}. No live process of this run is "
                "observed, but the evidence cannot prove closure. After you "
                "confirm that no process of the run is alive, run: "
                f"{CUSTODY_COMMAND} --active-dir {self.active_dir} "
                f"--release {item.marker} --apply"
            )
        for stage in self.stages:
            if stage.disposition == "preserve":
                steps.append(
                    f"{stage.stage}: HOLD ({stage.reason}). Preserve these bytes and "
                    f"recover writer/marker custody ({', '.join(stage.markers) or 'unknown destination'}); "
                    "neither age nor the stage name authorizes deletion."
                )
        return steps

    def to_dict(self) -> dict[str, object]:
        return {
            **asdict(self),
            "terminalized": self.terminalized,
            "retired": self.retired,
            "preserved": self.preserved,
            "remaining": self.remaining,
            "stages_removed": self.stages_removed,
            "stages_remaining": self.stages_remaining,
            "next_steps": self.next_steps(),
        }


def _positive_int(value: object) -> bool:
    return type(value) is int and value > 0


def _nonnegative_int(value: object) -> bool:
    return type(value) is int and value >= 0


def _process_identity(value: object) -> MarkerProcessIdentity:
    if not isinstance(value, dict) or not _positive_int(value.get("pid")):
        raise ActiveCustodyError("process_pid_invalid")
    birth, pgid = value.get("started_at_ns"), value.get("pgid")
    if birth is not None and not _positive_int(birth):
        raise ActiveCustodyError("process_birth_invalid")
    if pgid is not None and not _positive_int(pgid):
        raise ActiveCustodyError("process_group_invalid")
    return MarkerProcessIdentity(value["pid"], birth, pgid)


def _parse_guard_identity(path: Path, payload: object) -> MarkerProcessIdentity:
    if not isinstance(payload, dict):
        raise ActiveCustodyError("marker_payload_not_object")
    match = _MARKER_NAME.fullmatch(path.name)
    if (
        match is None
        or not _positive_int(payload.get("pid"))
        or payload["pid"] != int(match[1])
        or payload.get("token") != match[2]
    ):
        raise ActiveCustodyError("marker_identity_invalid")
    guard = _process_identity(payload.get("guard_process"))
    if guard.pid != payload["pid"]:
        raise ActiveCustodyError("guard_identity_disagrees_with_marker")
    return guard


def _parse_payload(path: Path, payload: object) -> MarkerRecord:
    guard = _parse_guard_identity(path, payload)
    assert isinstance(payload, dict)
    if (
        type(payload.get("schema_version")) is not int
        or payload["schema_version"] != ACTIVE_GUARD_MARKER_SCHEMA_VERSION
    ):
        raise ActiveCustodyError("marker_schema_unsupported")
    status = payload.get("status")
    if not isinstance(status, str) or status not in _STATUSES:
        raise ActiveCustodyError("marker_status_invalid")
    child_value = payload.get("child_process")
    child = None if child_value is None else _process_identity(child_value)
    launch = payload.get("child_launch_state")
    if launch not in _LAUNCH_STATES:
        raise ActiveCustodyError("child_launch_state_invalid")
    if (child is None) != (launch != "recorded"):
        raise ActiveCustodyError("child_launch_identity_inconsistent")
    if child is not None and child.pid == guard.pid:
        raise ActiveCustodyError("guard_and_child_identity_overlap")
    if launch == "not_started" and status not in {
        "guard_starting",
        "launch_prepared",
        "guard_exception",
        "completed",
        "finalizer_completed",
        "custody_reconciled",
    }:
        raise ActiveCustodyError("child_launch_status_inconsistent")
    if launch == "failed" and status not in {
        "spawn_failed",
        "guard_exception",
        "custody_reconciled",
    }:
        raise ActiveCustodyError("child_launch_status_inconsistent")
    closed = payload.get("descendants_closed")
    if closed is not None and type(closed) is not bool:
        raise ActiveCustodyError("descendants_closed_invalid")
    groups = payload.get("orphaned_process_groups")
    groups = [] if groups is None else groups
    if not isinstance(groups, list) or not all(_positive_int(g) for g in groups):
        raise ActiveCustodyError("orphaned_process_groups_invalid")
    record = MarkerRecord(
        path,
        payload=payload,
        guard=guard,
        child=child,
        orphaned_groups=tuple(sorted(set(groups))),
        descendants_closed=closed,
        artifact_scope=_artifact_scope(payload),
    )
    if status == "custody_reconciled":
        _validate_reconciliation(record)
    return record


def _validate_reconciliation(record: MarkerRecord) -> None:
    assert record.payload is not None and record.guard is not None
    receipt = record.payload.get("reconciliation")
    if not isinstance(receipt, dict):
        raise ActiveCustodyError("reconciliation_receipt_invalid")
    previous, reason = receipt.get("previous_status"), receipt.get("reason")
    if (
        type(receipt.get("schema_version")) is not int
        or receipt["schema_version"] != 1
        or not isinstance(previous, str)
        or previous not in _STATUSES
        or previous == "custody_reconciled"
        or reason not in (RECONCILED_REASON, OPERATOR_REASON)
        or not _positive_int(receipt.get("snapshot_processes"))
        or not isinstance(receipt.get("source_sha256"), str)
        or re.fullmatch(r"[0-9a-f]{64}", receipt["source_sha256"]) is None
    ):
        raise ActiveCustodyError("reconciliation_receipt_invalid")
    # A receipt written before group evidence existed lists none; it is valid
    # only for a record without orphaned groups.
    empty_groups = receipt.get("empty_process_groups", [])
    if (
        not isinstance(empty_groups, list)
        or not all(_positive_int(group) for group in empty_groups)
        or not set(record.orphaned_groups) <= set(empty_groups)
    ):
        raise ActiveCustodyError("reconciliation_group_evidence_invalid")
    identities = [("guard", record.guard)]
    if record.child is not None:
        identities.append(("child", record.child))
    evidence = receipt.get("evidence")
    if not isinstance(evidence, list) or len(evidence) != len(identities):
        raise ActiveCustodyError("reconciliation_evidence_invalid")
    for item, (role, identity) in zip(evidence, identities):
        if not isinstance(item, dict):
            raise ActiveCustodyError("reconciliation_evidence_invalid")
        expected = item.get("expected_started_at_ns")
        if (
            item.get("role") != role
            or not _positive_int(item.get("pid"))
            or item["pid"] != identity.pid
            or (expected is not None and not _positive_int(expected))
            or expected != identity.started_at_ns
        ):
            raise ActiveCustodyError("reconciliation_evidence_invalid")
        state, observed = item.get("state"), item.get("observed_started_at_ns")
        if state == "absent":
            valid = observed is None
        elif state == "identity_mismatch":
            valid = (
                expected is not None
                and _positive_int(observed)
                and observed != expected
            )
        elif state == "identity_unavailable":
            # Only an operator attestation may release inconclusive evidence.
            valid = (
                reason == OPERATOR_REASON
                and (observed is None or _nonnegative_int(observed))
                and (expected is None or observed is None or observed == 0)
            )
        else:
            valid = False
        if not valid:
            raise ActiveCustodyError("reconciliation_evidence_invalid")


def read_marker_record(path: Path) -> MarkerRecord:
    identity = None
    payload = None
    try:
        identity, raw = capture_stable_regular_file(
            path, label="active guard marker", max_bytes=_MAX_MARKER_BYTES
        )
        payload = loads_exact(raw.decode("utf-8", errors="strict"))
        record = _parse_payload(path, payload)
        return replace(record, identity=identity)
    except (OSError, ValueError) as exc:
        # Invalid schemas and incomplete bodies remain protective records. A
        # separately validated publisher can still prove which process lifetime
        # they concern; numeric PID coincidence alone cannot bind another run.
        guard = None
        if identity is not None:
            try:
                guard = _parse_guard_identity(path, payload)
            except ActiveCustodyError:
                pass
        scope = MarkerArtifactScope()
        if isinstance(payload, dict):
            try:
                scope = _artifact_scope(payload)
            except ActiveCustodyError:
                # Independently valid owner/cwd coordinates still bind an
                # invalid body, as the publisher identity does. The malformed
                # new scope remains an error, never an admitted record.
                legacy = {
                    key: value
                    for key, value in payload.items()
                    if key not in {"artifact_scope", "temporary_artifacts"}
                }
                scope = _artifact_scope(legacy)
                value = payload.get("artifact_scope")
                if isinstance(value, dict):
                    try:
                        scope = replace(
                            scope, checkout=_artifact_path(value.get("checkout"))
                        )
                    except ActiveCustodyError:
                        pass
        return MarkerRecord(
            path,
            identity,
            payload if isinstance(payload, dict) else None,
            guard=guard,
            error=str(exc),
            artifact_scope=scope,
        )


def _direct_directory(directory: Path, *, role: str) -> bool:
    try:
        metadata = directory.lstat()
    except FileNotFoundError:
        return False
    if not stat.S_ISDIR(metadata.st_mode) or metadata_is_link_like(metadata):
        raise ActiveCustodyError(f"{role} directory is not direct: {directory}")
    return True


def _iter_marker_paths(
    directory: Path, *, role: str, prefix: str = "guard-"
) -> Generator[Path]:
    if not _direct_directory(directory, role=role):
        return
    # Do not collapse enumeration/read failure into an empty custody set. Match
    # names before opening; a guard-shaped symlink, directory, or partial file
    # must produce a protective record rather than disappearing from the set.
    with os.scandir(directory) as entries:
        for entry in entries:
            if entry.name.startswith(prefix) and entry.name.lower().endswith(".json"):
                yield Path(entry.path)


def _read_listed_marker(path: Path, active_dir: Path) -> MarkerRecord | None:
    """Follow a concurrent retirement only with proof of the exact generation.

    The publisher moves a terminal record to retired/<pid> under its original
    token. Only a failed active read can need the history lookup. A family
    scan visits that history after the active scan, so it sees the row once.
    """
    record = read_marker_record(path)
    if record.error is None:
        return record
    if path.parent.parent == retired_guard_marker_dir(active_dir):
        # Old archive writers put the entire nested census in the receipt.
        # A family scan needs only a publisher to exclude a different birth.
        # Spend at most one extra marker of decode space on this cold path,
        # retaining neither the oversized body nor any authority to retire it.
        if record.identity is None:
            try:
                if path.lstat().st_size > _MAX_MARKER_BYTES:
                    payload = read_exact(
                        path, max_bytes=2 * _MAX_MARKER_BYTES, label="retired guard"
                    )
                    return replace(record, guard=_parse_guard_identity(path, payload))
            except (OSError, ValueError):
                pass
        return record
    match = _MARKER_NAME.fullmatch(path.name)
    if match is None:
        return record
    retired = retired_guard_marker_pid_dir(active_dir, match[1]) / path.name
    try:
        if not _direct_directory(retired.parent, role="retired marker"):
            return record
    except (OSError, ActiveCustodyError):
        return record
    if not read_marker_record(retired).terminal:
        return record
    try:
        path.lstat()
    except FileNotFoundError:
        return None
    except OSError:
        return record
    return record


def _active_buckets(
    active: Path, pids: Collection[str] | None = None
) -> Generator[Path]:
    """Use exactly the layout admitted by the state root, never union two inventories."""
    keyed = active.with_name(KEYED_ACTIVE_DIRNAME)
    try:
        metadata = active.lstat()
    except FileNotFoundError:
        metadata = None
    if metadata is None or stat.S_ISDIR(metadata.st_mode):
        if _direct_directory(keyed, role="keyed marker"):
            raise ActiveCustodyError(f"unsealed keyed guard layout: {keyed}")
        yield active
        return
    try:
        _, data = capture_stable_regular_file(
            active, label="guard layout seal", max_bytes=1
        )
    except (OSError, ValueError) as exc:
        raise ActiveCustodyError(f"invalid guard layout seal: {active}: {exc}") from exc
    if data:
        raise ActiveCustodyError(f"nonempty guard layout seal: {active}")
    if not _direct_directory(keyed, role="keyed marker"):
        return
    if pids is not None:
        for pid in sorted(pids):
            if not pid.isdecimal():
                raise ValueError(f"guard pid is not decimal: {pid!r}")
            yield keyed / pid
        return
    with os.scandir(keyed) as entries:
        for entry in entries:
            if entry.name.isdecimal():
                yield keyed / entry.name
            elif entry.name.startswith(
                ("guard-", ".guard-", ".molt-guard-launch-", ".molt-write-")
            ):
                raise ActiveCustodyError(
                    f"misplaced guard publication: {keyed / entry.name}"
                )


def iter_marker_records(active_dir: Path) -> Generator[MarkerRecord]:
    """Stream full payloads. Readers own ordering and see enumeration errors."""
    with closing(_active_buckets(active_dir)) as buckets:
        for bucket in buckets:
            with closing(_iter_marker_paths(bucket, role="active marker")) as paths:
                for path in paths:
                    if (record := _read_listed_marker(path, active_dir)) is not None:
                        yield record
                        del record


def guard_marker_records(
    active_dir: Path, guard_pids: Collection[int]
) -> tuple[MarkerRecord, ...]:
    """Read these guard pids' generations in active and retired custody.

    A sealed root lists only the captured PID buckets, active before retired.
    Match the pid namespace before reading files. Malformed records remain
    protective for global artifact custody. Run closure may exclude them only
    when a validated publisher birth proves a different lifetime; an unknown
    relationship remains protective for that run too.
    """
    names = {str(pid) for pid in guard_pids}
    if not names:
        return ()
    records: list[MarkerRecord] = []
    # Active custody is bounded by live guards; history is keyed by pid, so
    # each captured pid lists only its own directory.
    for directory, role in (
        *((bucket, "active marker") for bucket in _active_buckets(active_dir, names)),
        *(
            (retired_guard_marker_pid_dir(active_dir, name), "retired marker")
            for name in sorted(names)
        ),
    ):
        paths = _iter_marker_paths(directory, role=role)
        for path in sorted(p for p in paths if p.name.split("-", 2)[1] in names):
            if (record := _read_listed_marker(path, active_dir)) is not None:
                records.append(record)
    return tuple(records)


def active_guard_blockers(active_dir: Path) -> tuple[str, ...]:
    """Name every record that protects artifacts, filesystem-only."""
    blockers: list[str] = []
    try:
        for record in iter_marker_records(active_dir):
            if not record.terminal:
                blockers.append(
                    f"{record.path} "
                    f"({record.status if record.error is None else record.error})"
                )
            # Do not keep the previous full payload while reading the next.
            del record
    except (OSError, ValueError) as exc:
        blockers.append(f"{active_dir}: {exc}")
    return tuple(sorted(blockers))


def has_active_guard_marker(active_dir: Path) -> bool:
    """Filesystem-only protective projection shared with disk reclamation."""
    try:
        with closing(iter_marker_records(active_dir)) as records:
            for record in records:
                if not record.terminal:
                    return True
                del record
    except (OSError, ValueError):
        return True
    return False


@dataclass(frozen=True, slots=True)
class ArtifactGuard:
    record: MarkerRecord
    state: str
    reason: str
    active_dir: Path

    @property
    def release_command(self) -> str:
        if self.record.path == self.active_dir:
            return f"{CUSTODY_COMMAND} --active-dir {self.active_dir}"
        return (
            f"{CUSTODY_COMMAND} --active-dir {self.active_dir} "
            f"--release {self.record.path} --apply"
        )


def artifact_guard_records(
    active_dirs: Collection[Path],
    *,
    snapshot: Callable[[], Mapping[int, ProcessSampleView]] | None = None,
) -> tuple[ArtifactGuard, ...]:
    """Observe artifact protection without changing any marker or scratch.

    Capture records before one complete native snapshot, as reconciliation
    does. Closed orphan records protect nothing even before an operator moves
    them out of active/. Unavailable observations preserve each record's own
    scope; they never turn a scoped record into artifact-root protection.
    """
    records: list[tuple[Path, MarkerRecord]] = []
    for directory in sorted(set(active_dirs), key=str):
        try:
            records.extend(
                (directory, record)
                for record in iter_marker_records(directory)
                if not record.terminal
            )
        except (OSError, ValueError) as exc:
            records.append((directory, MarkerRecord(directory, error=str(exc))))
    if not records:
        return ()
    if snapshot is None:
        from molt.process_model import sample_processes

        snapshot = sample_processes
    now_s = time.time()
    snapshot_error = None
    try:
        samples = _validated_snapshot(snapshot)
        if os.getpid() not in samples:
            raise ActiveCustodyError("process snapshot omits its own reader")
    except (OSError, ValueError, RuntimeError) as exc:
        samples = {}
        snapshot_error = str(exc)
    guards = []
    for directory, record in records:
        if record.error is not None:
            guards.append(
                ArtifactGuard(
                    record, "ambiguous", f"marker_invalid: {record.error}", directory
                )
            )
        elif snapshot_error is not None:
            guards.append(
                ArtifactGuard(
                    record,
                    "ambiguous",
                    f"snapshot_unavailable: {snapshot_error}",
                    directory,
                )
            )
        else:
            observed = observe_custody(record, samples, now_s=now_s)
            if observed.state != "closed":
                guards.append(
                    ArtifactGuard(record, observed.state, observed.reason, directory)
                )
    return tuple(guards)


@contextmanager
def _marker_lock(path: Path, *, create_parent: bool = True) -> Generator[Path]:
    canonical = canonical_file_leaf(
        path, create_parent=create_parent, role="active marker"
    )
    lock_path = canonical_file_leaf(
        canonical.with_suffix(".lock"),
        create_parent=create_parent,
        role="active marker lock",
    )
    handle = _acquire_file_lock(
        lock_path,
        timeout_s=2.0,
        timeout_message="active marker publication lock timed out",
    )
    try:
        with _file_lock_owned_operation(handle, expected_lock_path=lock_path):
            yield canonical
    finally:
        _release_file_lock(handle)


def read_published_marker_record(path: Path) -> MarkerRecord:
    """Capture an inherited guard's immutable snapshot under its publisher lock.

    Bootstrap reads may overlap child-birth/telemetry publication. Complete the
    stable-file read, including its closing identity fences, while holding the
    same lock as updates and retirement. Consumers inspect the decoded snapshot;
    they must not revalidate the mutable path after releasing this lock.
    """
    try:
        with _marker_lock(path, create_parent=False) as canonical:
            return read_marker_record(canonical)
    except (OSError, ValueError, RuntimeError) as exc:
        return MarkerRecord(path, error=str(exc))


def _marker_bytes(payload: Mapping[str, object]) -> bytes:
    """Reject an unreadable generation before touching its predecessor."""
    data = encode_exact(payload, indent=None)
    if len(data) > _MAX_MARKER_BYTES:
        raise ActiveCustodyError(
            f"guard marker needs {len(data)} bytes, limit {_MAX_MARKER_BYTES}"
        )
    return data


def write_active_guard_marker(path: Path, payload: Mapping[str, object]) -> None:
    """Exclusively publish one launch; leave every prior evidence record intact."""
    record = _parse_payload(path, dict(payload))
    # Only this exclusive, before-launch state can prove that a partial
    # initial publication has no child custody. Updates never use this role.
    initial = (
        record.status == "guard_starting"
        and payload["child_launch_state"] == "not_started"
        and record.child is None
        and not record.orphaned_groups
    )
    with _marker_lock(path) as canonical:
        atomic_write_bytes(
            canonical,
            _marker_bytes(payload),
            exclusive=True,
            durability=_RECORDS,
            purpose="guard-launch" if initial else "write",
        )


def update_active_guard_marker(
    path: Path, token: str, *, status: str, **fields: object
) -> bool:
    """Serialize producer updates with reconciliation; never replace bad custody."""
    with _marker_lock(path) as canonical:
        record = read_marker_record(canonical)
        if (
            record.error is not None
            or record.payload is None
            or record.payload.get("token") != token
            or record.status == "custody_reconciled"
        ):
            return False
        immutable = {
            "schema_version",
            "pid",
            "token",
            "guard_process",
            "created_at",
            "artifact_scope",
            "path",
            "cwd",
        }
        if immutable.intersection(fields):
            raise ActiveCustodyError(
                "producer update changes immutable marker identity"
            )
        # The guard result owns the census. The marker needs the same
        # bounded closure evidence as the scratch receipt, once per update.
        scratch = fields.get("temporary_artifacts")
        if isinstance(scratch, Mapping) and isinstance(
            closure := scratch.get("closure"), Mapping
        ):
            fields["temporary_artifacts"] = {
                **scratch,
                "closure": _scratch.closure_facts(closure),
            }
        payload = {
            **record.payload,
            **fields,
            "status": status,
            "updated_at": utc_timestamp(),
        }
        if fields.get("child_process") is not None:
            payload["child_launch_state"] = "recorded"
        updated = _parse_payload(canonical, payload)
        if record.child is not None and (
            updated.child is None
            or updated.child.pid != record.child.pid
            or updated.child.pgid != record.child.pgid
            or (
                record.child.started_at_ns is not None
                and updated.child.started_at_ns != record.child.started_at_ns
            )
        ):
            raise ActiveCustodyError("producer update changes recorded child identity")
        previous_launch = record.payload.get("child_launch_state")
        launch = payload["child_launch_state"]
        if launch != previous_launch and (
            launch == "not_started"
            or previous_launch in {"recorded", "failed"}
            or (launch == "failed" and previous_launch != "pending")
        ):
            raise ActiveCustodyError("producer update reverses child launch boundary")
        atomic_write_bytes(canonical, _marker_bytes(payload), durability=_RECORDS)
    return True


def _process_evidence(
    role: str, identity: MarkerProcessIdentity, samples: Mapping[int, ProcessSampleView]
) -> ProcessCustodyEvidence:
    sample = samples.get(identity.pid)
    observed = None if sample is None else sample.started_at_ns
    expected = identity.started_at_ns
    state = (
        "absent"
        if sample is None
        else "identity_unavailable"
        # Linux processes born before the first boot-clock tick have a zero
        # birth. Preserve that native fact: zero is not a comparable positive
        # birth under the marker protocol.
        if observed is None or observed == 0 or expected is None
        else "identity_match"
        if observed == expected
        else "identity_mismatch"
    )
    return ProcessCustodyEvidence(role, identity.pid, expected, observed, state)


# A process born after its record's last update cannot be a process the record
# saw. Ages are whole seconds on the sampler's own clock and the update time is
# wall time, so the margin also bounds a backward wall-clock step.
GROUP_REUSE_MARGIN_S = 300


def _wall_seconds(value: object) -> float | None:
    if not isinstance(value, str):
        return None
    try:
        parsed = datetime.fromisoformat(value)
    except ValueError:
        return None
    return None if parsed.tzinfo is None else parsed.timestamp()


def _reborn_groups(
    record: MarkerRecord,
    groups: Collection[int],
    samples: Mapping[int, ProcessSampleView],
    now_s: float,
) -> frozenset[int]:
    """Recorded groups whose pid a process born after the record now holds.

    The kernel gave that process the pid only after the recorded group had no
    member, so every member of a present group with that id is new.
    """
    updated = None if record.payload is None else record.payload.get("updated_at")
    updated_s = _wall_seconds(updated)
    if not groups or updated_s is None:
        return frozenset()
    newer_than = now_s - updated_s - GROUP_REUSE_MARGIN_S
    return frozenset(
        group
        for group in groups
        if (holder := samples.get(group)) is not None
        and type(holder.elapsed_sec) is int
        and 0 <= holder.elapsed_sec < newer_than
    )


def observe_custody(
    record: MarkerRecord, samples: Mapping[int, ProcessSampleView], *, now_s: float
) -> CustodyObservation:
    """Judge a parsed record's guard, child and child group in one snapshot.

    ``now_s`` is the wall time just before the snapshot.
    """
    assert record.error is None and record.guard is not None
    identities = [("guard", record.guard)]
    if record.child is not None:
        identities.append(("child", record.child))
    evidence = tuple(
        _process_evidence(role, identity, samples) for role, identity in identities
    )
    for item in evidence:
        if item.state == "identity_match":
            return CustodyObservation(
                "live", f"{item.role}_process_identity_match", evidence
            )
    present_groups = {sample.pgid for sample in samples.values()}
    child = record.child
    if child is not None and child.pgid is not None:
        # A reused leader pid proves its old group empty: the kernel does not
        # give a new process a pid that still names a live group.
        leader_reused = (
            evidence[-1].state == "identity_mismatch" and child.pgid == child.pid
        )
        if not leader_reused and child.pgid in present_groups:
            return CustodyObservation(
                "live", "child_process_group_still_present", evidence
            )
    # Groups the producer saw outlive its child, while its closure is open.
    # Their leaders are not recorded, so only an empty group, or one whose id a
    # process born after the record holds, proves closure.
    open_groups = () if record.terminal else record.orphaned_groups
    reborn = _reborn_groups(record, open_groups, samples, now_s)
    if present_groups.intersection(open_groups) - reborn:
        return CustodyObservation(
            "live", "orphaned_process_group_still_present", evidence
        )
    recorded_groups = set(open_groups)
    if child is not None and child.pgid is not None:
        recorded_groups.add(child.pgid)
    empty_groups = tuple(sorted(recorded_groups - (present_groups - reborn)))
    if record.payload is not None and (
        record.payload.get("child_launch_state") == "pending"
    ):
        # The guard died between the launch boundary and the child record.
        return CustodyObservation(
            "ambiguous", "child_launch_identity_unpublished", evidence, empty_groups
        )
    for item in evidence:
        if item.state == "identity_unavailable":
            return CustodyObservation(
                "ambiguous",
                f"{item.role}_process_identity_unavailable",
                evidence,
                empty_groups,
            )
    return CustodyObservation("closed", RECONCILED_REASON, evidence, empty_groups)


def _scratch_closure(
    observation: CustodyObservation, *, authority: str, snapshot_processes: int
) -> dict[str, object]:
    return {
        "schema": "molt.guard-scratch-closure.v1",
        "authority": authority,
        "closed": True,
        "reason": observation.reason,
        "snapshot_processes": snapshot_processes,
        "process_evidence": [asdict(item) for item in observation.evidence],
        "empty_process_groups": list(observation.empty_groups),
    }


def _scratch_generation(record: MarkerRecord) -> Path | None:
    assert record.payload is not None
    outcome = record.payload.get("temporary_artifacts")
    if not isinstance(outcome, Mapping):
        return None
    return _scratch.scratch_generation(str(record.payload["token"]), outcome)


def _resolve_scratch(
    record: MarkerRecord, marker: Path, closure: Mapping[str, object] | None
) -> Mapping[str, object] | None:
    try:
        generation = _scratch_generation(record)
    except ValueError as exc:
        return {"state": "error", "resolved": False, "error": str(exc)}
    if generation is None:
        return None
    return _scratch.resolve_guard_scratch(
        generation, guard_marker=marker, closure=closure
    )


def _inspect_scratch(record: MarkerRecord) -> Mapping[str, object] | None:
    try:
        generation = _scratch_generation(record)
    except ValueError as exc:
        return {"state": "error", "error": str(exc)}
    if generation is None:
        return None
    return {
        "generation": str(generation),
        "state": _scratch.inspect_guard_scratch(generation),
    }


def _publish_retired(canonical: Path) -> Path:
    """Move a resolved record into history; no durability barrier.

    A crash that rolls the move back leaves a terminal record in active/,
    which blocks nothing and which the next sweep retires again.
    """
    retired = retired_guard_marker_pid_dir(
        canonical.parent, canonical.name.split("-", 2)[1]
    )
    retired.mkdir(parents=True, exist_ok=True)
    destination = retired / canonical.name
    namespace_move_exclusive(canonical, destination)
    return destination


def _discard_marker_lock(lock: Path) -> bool:
    """Delete the lock of a marker that left active/.

    A later holder of this lock finds no marker and writes nothing: markers
    are published exclusively under fresh tokens. Windows refuses to delete
    a lock that a contender holds open; the next full sweep removes it.
    """
    try:
        lock.unlink(missing_ok=True)
    except PermissionError:
        return False
    return True


def _retire(
    path: Path,
    accepts: Callable[[MarkerRecord], bool],
    decision: ReconciliationDecision,
    closure: Mapping[str, object] | None,
) -> ReconciliationDecision:
    """Move one terminal record out of active/ once its scratch resolves.

    ``accepts`` binds the record read under the lock to the caller's
    evidence: the generation a reconciliation judged, or the producer token.
    """
    scratch: Mapping[str, object] | None = None
    try:
        with _marker_lock(path) as canonical:
            current = read_marker_record(canonical)
            if current.error is not None or not accepts(current):
                return replace(
                    decision, retirement="marker_changed_during_reconciliation"
                )
            if not current.terminal:
                return replace(decision, retirement="marker_not_terminal")
            scratch = _resolve_scratch(current, canonical, closure)
            if scratch is not None and not scratch["resolved"]:
                return replace(
                    decision, scratch=scratch, retirement=f"scratch_{scratch['state']}"
                )
            destination = _publish_retired(canonical)
    except (OSError, ValueError, RuntimeError) as exc:
        return replace(
            decision, scratch=scratch, retirement=f"marker_retirement_failed: {exc}"
        )
    _discard_marker_lock(canonical.with_suffix(".lock"))
    return replace(decision, scratch=scratch, retired_to=str(destination))


def retire_active_guard_marker(path: Path, token: str) -> Path | None:
    """The producer retires its own resolved marker as its last act.

    The marker stays when the guard raised (a non-terminal status) or when
    its scratch is leased or indeterminate; a later sweep resolves both.
    """
    decision = _retire(
        path,
        lambda record: (
            record.payload is not None and record.payload.get("token") == token
        ),
        ReconciliationDecision(str(path), "retire", "terminal_status", None),
        None,
    )
    return None if decision.retired_to is None else Path(decision.retired_to)


def _publish_reconciliation(
    record: MarkerRecord,
    decision: ReconciliationDecision,
    *,
    timestamp: str,
    snapshot_processes: int,
) -> tuple[ReconciliationDecision, StableRegularFileIdentity | None]:
    try:
        with _marker_lock(record.path) as canonical:
            current = read_marker_record(canonical)
            if current.identity != record.identity or current.error is not None:
                return (
                    replace(
                        decision,
                        disposition="preserve",
                        reason="marker_changed_during_reconciliation",
                    ),
                    None,
                )
            assert current.payload is not None and record.identity is not None
            payload = {
                **current.payload,
                "status": "custody_reconciled",
                "updated_at": timestamp,
                "reconciliation": {
                    "schema_version": 1,
                    "reconciled_at": timestamp,
                    "snapshot_processes": snapshot_processes,
                    "previous_status": decision.previous_status,
                    "reason": decision.reason,
                    "source_sha256": record.identity.sha256,
                    "evidence": [asdict(item) for item in decision.evidence],
                    "empty_process_groups": list(decision.empty_process_groups),
                },
            }
            _parse_payload(canonical, payload)
            atomic_write_bytes(canonical, _marker_bytes(payload), durability=_RECORDS)
            published = read_marker_record(canonical)
    except (OSError, ValueError, RuntimeError) as exc:
        return (
            replace(
                decision,
                disposition="preserve",
                reason=f"marker_publication_failed: {exc}",
            ),
            None,
        )
    return replace(decision, applied=True), published.identity


def _release_invalid(
    record: MarkerRecord, decision: ReconciliationDecision
) -> ReconciliationDecision:
    """Move an operator-released unreadable record, byte for byte, to history."""
    try:
        with _marker_lock(record.path) as canonical:
            current = read_marker_record(canonical)
            if current.identity is None or current.identity != record.identity:
                return replace(
                    decision, retirement="marker_changed_during_reconciliation"
                )
            destination = _publish_retired(canonical)
    except (OSError, ValueError, RuntimeError) as exc:
        return replace(decision, retirement=f"marker_retirement_failed: {exc}")
    _discard_marker_lock(canonical.with_suffix(".lock"))
    return replace(decision, applied=True, retired_to=str(destination))


def _reconcile_record(
    record: MarkerRecord,
    samples: Mapping[int, ProcessSampleView],
    *,
    apply: bool,
    operator: bool,
    timestamp: str,
    now_s: float,
) -> ReconciliationDecision:
    path = str(record.path)
    if record.error is not None:
        decision = ReconciliationDecision(
            path, "preserve", f"marker_invalid: {record.error}", record.status
        )
        if operator and apply:
            if record.identity is None:
                return replace(
                    decision, retirement="marker_is_not_a_regular_file; inspect it"
                )
            return _release_invalid(record, replace(decision, disposition="release"))
        return decision
    observation = observe_custody(record, samples, now_s=now_s)
    closure = None
    if observation.state == "closed" or (operator and observation.state == "ambiguous"):
        closure = _scratch_closure(
            observation,
            authority="operator-attested" if operator else "reconciled-custody",
            snapshot_processes=len(samples),
        )
    if record.terminal:
        guard = observation.evidence[0]
        if guard.state in {"identity_match", "identity_unavailable"}:
            # The producer is still finishing; it retires its own marker.
            return ReconciliationDecision(
                path,
                "already_terminal",
                f"guard_process_{guard.state}",
                record.status,
                observation.evidence,
            )
        if observation.state == "live":
            # A live child or child-group member is unresolved custody.
            return ReconciliationDecision(
                path,
                "already_terminal",
                observation.reason,
                record.status,
                observation.evidence,
            )
        decision = ReconciliationDecision(
            path, "retire", "terminal_status", record.status, observation.evidence
        )
    elif closure is not None:
        decision = ReconciliationDecision(
            path,
            "terminalize",
            OPERATOR_REASON if operator else observation.reason,
            record.status,
            observation.evidence,
            observation.empty_groups,
        )
    else:
        return ReconciliationDecision(
            path, "preserve", observation.reason, record.status, observation.evidence
        )
    if not apply:
        scratch = _inspect_scratch(record)
        if (
            scratch is not None
            and scratch.get("state") in {"leased", "indeterminate"}
            and closure is None
        ):
            decision = replace(decision, retirement=f"scratch_{scratch['state']}")
        return replace(decision, scratch=scratch)
    expected = record.identity
    if decision.disposition == "terminalize":
        decision, expected = _publish_reconciliation(
            record, decision, timestamp=timestamp, snapshot_processes=len(samples)
        )
        if not decision.applied:
            return decision
    decision = _retire(
        record.path, lambda current: current.identity == expected, decision, closure
    )
    if decision.disposition == "retire":
        if decision.retired_to is None:
            return replace(decision, disposition="already_terminal")
        return replace(decision, applied=True)
    return decision


def _validated_snapshot(
    snapshot: Callable[[], Mapping[int, ProcessSampleView]],
) -> dict[int, ProcessSampleView]:
    samples = dict(snapshot())
    if not samples:
        raise ActiveCustodyError("process snapshot contains no usable rows")
    for pid, sample in samples.items():
        if (
            not _positive_int(pid)
            or type(sample.pid) is not int
            or sample.pid != pid
            or (
                sample.started_at_ns is not None
                and not _nonnegative_int(sample.started_at_ns)
            )
            or (
                sample.pgid is not None
                and (type(sample.pgid) is not int or sample.pgid < 0)
            )
        ):
            raise ActiveCustodyError("process snapshot contains invalid identity rows")
    return samples


def _release_records(
    active_dir: Path, release: Collection[Path]
) -> tuple[MarkerRecord, ...]:
    if not _direct_directory(active_dir, role="active marker"):
        raise ActiveCustodyError(f"active marker directory is absent: {active_dir}")
    root = active_dir.resolve(strict=True)
    records = []
    for raw in release:
        path = Path(raw).absolute()
        if (
            _MARKER_NAME.fullmatch(path.name) is None
            or path.parent.resolve(strict=False) != root
        ):
            raise ActiveCustodyError(
                f"release names no guard marker in {active_dir}: {raw}"
            )
        if not os.path.lexists(path):
            raise ActiveCustodyError(f"release names no existing marker: {raw}")
        records.append(read_marker_record(root / path.name))
    return tuple(records)


@dataclass(frozen=True, slots=True)
class PublicationStageDecision:
    stage: str
    markers: tuple[str, ...]
    disposition: str
    reason: str
    removed: bool = False


@dataclass(frozen=True, slots=True)
class _PublicationStage:
    path: Path
    markers: tuple[Path, ...]
    identity: StableRegularFileIdentity | None = None
    record: MarkerRecord | None = None
    error: str | None = None


def _guard_stage_key(path: Path) -> str | None:
    return staged_file_destination_key(
        path, purpose="write", suffix=".tmp"
    ) or staged_file_destination_key(path, purpose="guard-launch", suffix=".tmp")


def _publication_namespace(
    active_dir: Path,
) -> tuple[dict[str, list[Path]], list[tuple[Path, str]]]:
    """Join names once per observation, without reading unrelated payloads."""
    destinations: dict[str, list[Path]] = {}
    stages: list[tuple[Path, str]] = []
    if not _direct_directory(active_dir, role="active marker"):
        return destinations, stages
    with os.scandir(active_dir) as entries:
        for entry in entries:
            path = Path(entry.path)
            if _LOCK_NAME.fullmatch(entry.name):
                marker = path.with_suffix(".json")
                destinations.setdefault(staging_destination_key(marker), []).append(
                    marker
                )
            elif (key := _guard_stage_key(path)) is not None:
                stages.append((path, key))
    return destinations, stages


def _publication_stages(
    active_dir: Path,
) -> tuple[tuple[_PublicationStage, ...], tuple[Path, ...]]:
    """Capture stage generations and all plausible lock owners before sampling."""
    destinations, stages = _publication_namespace(active_dir)
    captured = []
    for path, key in stages:
        matching = tuple(destinations.get(key, ()))
        if len(matching) != 1:
            captured.append(
                _PublicationStage(path, matching, error="stage_writer_custody_unknown")
            )
            continue
        marker = matching[0]
        identity = None
        record = None
        error = None
        try:
            identity, raw = capture_stable_regular_file(
                path, label="guard publication stage", max_bytes=_MAX_MARKER_BYTES
            )
            try:
                payload = loads_exact(raw.decode("utf-8", errors="strict"))
            except (ValueError, UnicodeError):
                # Partial initial bytes require the before-launch role; partial
                # updates require captured committed custody.
                pass
            else:
                record = _parse_payload(marker, payload)
        except (OSError, ValueError) as exc:
            error = str(exc)
        captured.append(_PublicationStage(path, matching, identity, record, error))
    locks = tuple(
        marker.with_suffix(".lock")
        for matching in destinations.values()
        for marker in matching
    )
    return tuple(captured), locks


def _include_late_stages(
    active_dir: Path, captured: tuple[_PublicationStage, ...]
) -> tuple[_PublicationStage, ...]:
    # A producer may crash between the first inventory and the process table.
    # A second names-only scan preserves those late stages and their owners;
    # it never evaluates their bytes against an older process snapshot.
    destinations, names = _publication_namespace(active_dir)
    observed = {stage.path: stage for stage in captured}
    for path, key in names:
        candidates = tuple(destinations.get(key, ()))
        prior = observed.get(path)
        if prior is None:
            observed[path] = _PublicationStage(
                path, candidates, error="stage_observed_after_snapshot"
            )
        elif set(candidates) != set(prior.markers):
            observed[path] = replace(
                prior,
                markers=tuple(dict.fromkeys((*prior.markers, *candidates))),
                error="stage_destinations_changed",
            )
    return tuple(observed.values())


def _reconcile_publication_stage(
    stage: _PublicationStage,
    committed: MarkerRecord | None,
    samples: Mapping[int, ProcessSampleView],
    *,
    now_s: float,
    apply: bool,
) -> PublicationStageDecision:
    decision = PublicationStageDecision(
        str(stage.path),
        tuple(str(marker) for marker in stage.markers),
        "preserve",
        stage.error or "stage_writer_custody_unknown",
    )
    if stage.error is not None or len(stage.markers) != 1 or stage.identity is None:
        return decision
    marker = stage.markers[0]
    lock = marker.with_suffix(".lock")
    try:
        handle = _try_acquire_file_lock(lock, create=False)
    except (OSError, ValueError) as exc:
        return replace(decision, reason=f"stage_lock_unavailable: {exc}")
    if handle is None:
        return replace(decision, reason="stage_writer_lock_busy")
    try:
        with _file_lock_owned_operation(handle, expected_lock_path=lock):
            # A truncated update cannot reconstruct lost committed custody.
            # Only the exclusive before-launch role proves there was no child.
            # A present PID with unavailable birth stays HOLD, including reuse.
            records = [
                record for record in (committed, stage.record) if record is not None
            ]
            if not records:
                if (
                    staged_file_destination_key(
                        stage.path, purpose="guard-launch", suffix=".tmp"
                    )
                    is None
                ):
                    return replace(decision, reason="stage_committed_custody_missing")
                match = _MARKER_NAME.fullmatch(marker.name)
                assert match is not None
                if int(match[1]) in samples:
                    return replace(decision, reason="stage_writer_birth_unavailable")
            for record in records:
                if record.error is not None:
                    return replace(
                        decision, reason="stage_committed_custody_unreadable"
                    )
                observation = observe_custody(record, samples, now_s=now_s)
                if observation.state != "closed":
                    return replace(decision, reason=observation.reason)
            # The same lock excludes all cooperative stage writers. Bind both
            # the captured stage and its committed record across the snapshot.
            if committed is None:
                if os.path.lexists(marker):
                    return replace(decision, reason="stage_marker_changed")
            elif read_marker_record(marker).identity != committed.identity:
                return replace(decision, reason="stage_marker_changed")
            current, _ = capture_stable_regular_file(
                stage.path, label="guard publication stage", max_bytes=_MAX_MARKER_BYTES
            )
            if current != stage.identity:
                return replace(decision, reason="stage_changed")
            if apply:
                stage.path.unlink()
            return replace(
                decision,
                disposition="remove",
                reason="stage_writer_and_custody_closed",
                removed=apply,
            )
    except (OSError, ValueError) as exc:
        return replace(decision, reason=f"stage_custody_changed: {exc}")
    finally:
        _release_file_lock(handle)


def _discard_orphan_locks(
    captured: Collection[Path],
    samples: Mapping[int, ProcessSampleView],
    *,
    protected: Collection[Path] = (),
) -> int:
    """Retire only pre-snapshot locks of absent, fresh-token producers."""
    removed = 0
    for lock in sorted(captured):
        marker = lock.with_suffix(".json")
        match = _MARKER_NAME.fullmatch(marker.name)
        if match is None or lock in protected or int(match[1]) in samples:
            continue
        if os.path.lexists(marker):
            continue
        if not os.path.lexists(lock):
            continue
        handle = _try_acquire_file_lock(lock, create=False)
        if handle is None:
            continue
        try:
            # All late stages were held by the post-snapshot names scan. The
            # captured producer is absent, and fresh tokens prohibit reuse.
            with _file_lock_owned_operation(handle, expected_lock_path=lock):
                orphan = not os.path.lexists(marker)
        finally:
            _release_file_lock(handle)
        if orphan and _discard_marker_lock(lock):
            removed += 1
    return removed


def reconcile_active_guard_markers(
    active_dir: Path,
    snapshot: Callable[[], Mapping[int, ProcessSampleView]],
    *,
    apply: bool = False,
    release: Collection[Path] = (),
) -> ReconciliationReport:
    """Read generations, take one snapshot, then optionally resolve records.

    A record with proven closure becomes ``custody_reconciled``. A terminal
    record whose guard is gone, and whose scratch resolves, leaves active/.
    ``release`` names records an operator attests closed: inconclusive and
    unreadable evidence then resolves too, but live evidence never does.

    Capturing records before the snapshot prevents an older snapshot from
    classifying a newly launched guard as absent. Publication holds the same
    lock as the producer and compares the full physical/content generation.
    Unlike observation-only readers, reconciliation deliberately retains all
    parsed generations until that later snapshot can classify them safely.
    The injected snapshot must be the complete native process table, never a
    selected group, cache, failed query, or empty result.
    """
    records = (
        _release_records(active_dir, release)
        if release
        else tuple(
            sorted(iter_marker_records(active_dir), key=lambda record: record.path)
        )
    )
    stages, captured_locks = _publication_stages(active_dir)
    committed = {record.path: record for record in records}
    now_s = time.time()
    samples = _validated_snapshot(snapshot)
    stages = _include_late_stages(active_dir, stages)
    if release:
        released = {record.path for record in records}
        stages = tuple(
            stage for stage in stages if released.intersection(stage.markers)
        )
    stage_decisions = tuple(
        _reconcile_publication_stage(
            stage,
            committed.get(stage.markers[0]) if len(stage.markers) == 1 else None,
            samples,
            now_s=now_s,
            apply=apply,
        )
        for stage in stages
    )
    held_markers = {
        Path(marker)
        for stage in stage_decisions
        if stage.disposition == "preserve"
        for marker in stage.markers
    }
    timestamp = utc_timestamp()
    decisions = tuple(
        replace(
            _reconcile_record(
                record,
                samples,
                apply=False,
                operator=False,
                timestamp=timestamp,
                now_s=now_s,
            ),
            retirement="publication_stage_unresolved",
        )
        if record.path in held_markers
        else _reconcile_record(
            record,
            samples,
            apply=apply,
            operator=bool(release),
            timestamp=timestamp,
            now_s=now_s,
        )
        for record in records
    )
    removed_locks = 0
    retention: list[Mapping[str, object]] = []
    if apply:
        # Adopted payloads are retained failures; apply the retention bound
        # once per scratch root, outside every marker lock.
        roots = sorted(
            {
                Path(str(item.scratch["generation"])).parent
                for item in decisions
                if item.scratch is not None and "generation" in item.scratch
            }
        )
        retention = [
            {"root": str(root), **_scratch.reclaim_terminal_scratch(root)}
            for root in roots
            if root.is_dir()
        ]
        if not release:
            removed_locks = _discard_orphan_locks(
                captured_locks,
                samples,
                protected={path.with_suffix(".lock") for path in held_markers},
            )
    return ReconciliationReport(
        str(active_dir.absolute()),
        len(samples),
        apply,
        decisions,
        removed_locks,
        tuple(retention),
        stage_decisions,
    )


def _active_work_count(active_dir: Path, *, stop_after: int) -> tuple[int, int]:
    markers = stages = 0
    try:
        with os.scandir(active_dir) as entries:
            for entry in entries:
                if _MARKER_NAME.fullmatch(entry.name):
                    markers += 1
                elif _guard_stage_key(Path(entry.name)) is not None:
                    stages += 1
                if markers + stages >= stop_after:
                    break
    except FileNotFoundError:
        return 0, 0
    return markers, stages


def _sweep_baseline(state_root: Path) -> tuple[int, int]:
    try:
        receipt = read_exact(
            state_root / _SWEEP_RECEIPT, max_bytes=1024 * 1024, label="custody sweep"
        )
    except (OSError, ValueError):
        return 0, 0
    remaining = receipt.get("remaining") if isinstance(receipt, dict) else None
    stages = receipt.get("stages_remaining", 0) if isinstance(receipt, dict) else 0
    return (
        (remaining, stages)
        if type(remaining) is int
        and remaining >= 0
        and type(stages) is int
        and stages >= 0
        else (0, 0)
    )


def record_custody_sweep(report: ReconciliationReport) -> None:
    """Publish what one applied full sweep left, for the next guard's gate."""
    state_root = Path(report.active_dir).parent
    write_exact(
        state_root / _SWEEP_RECEIPT,
        {
            "schema_version": 1,
            "swept_at": utc_timestamp(),
            "remaining": report.remaining,
            "stages_remaining": report.stages_remaining,
            "next_steps": report.next_steps(),
        },
        durability=_RECORDS,
    )


def sweep_active_guard_markers(
    active_dir: Path, snapshot: Callable[[], Mapping[int, ProcessSampleView]]
) -> ReconciliationReport | None:
    """Reconcile active/ after marker growth or a newly discovered stage.

    The gate stops after ``AUTO_SWEEP_LIMIT`` + 1 matching active names, so an
    exiting guard never scans retired history. Returns None when no sweep ran.
    """
    state_root = active_dir.parent
    markers, stages = _active_work_count(active_dir, stop_after=AUTO_SWEEP_LIMIT + 1)
    if markers + stages > AUTO_SWEEP_LIMIT or (
        markers <= AUTO_SWEEP_GROWTH and not stages
    ):
        return None
    previous_markers, previous_stages = _sweep_baseline(state_root)
    # One newly discovered stage is enough, even if its initial marker never
    # committed. Held residue does not force a full snapshot on every exit.
    if (
        stages <= previous_stages
        and markers <= 2 * previous_markers + AUTO_SWEEP_GROWTH
    ):
        return None
    handle = _try_acquire_file_lock(state_root / _SWEEP_LOCK)
    if handle is None:
        return None  # Another guard is sweeping the same records.
    try:

        def complete_snapshot() -> Mapping[int, ProcessSampleView]:
            samples = dict(snapshot())
            # Capture generations first, then this complete native table.
            if os.getpid() not in samples:
                raise ActiveCustodyError("process snapshot omits its own reader")
            return samples

        report = reconcile_active_guard_markers(
            active_dir, complete_snapshot, apply=True
        )
        record_custody_sweep(report)
    finally:
        _release_file_lock(handle)
    return report

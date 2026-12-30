"""Artifact records and their one collector (storage_authority.md, HF-1047).

Every Cargo target Molt builds into, or finds under an artifact root, has one
record in an index on the target's own volume. The record holds identity
only: kind, the path relative to the index anchor, and the leasing checkout.
Its file mtime is the last use, which only producers move (I4).

One lock per record serializes use against retirement. Every canonical Cargo
admission holds it shared until its process exits; the collector takes it
exclusive and keeps it while it moves the target to a tombstone and removes
the record (I3); it deletes the tombstone after it releases the locks. A queue run also holds the target's run-owner lock exclusive for its
whole life (``hold_run``); the collector skips a target a run owns. Lock files
are never removed: unlinking a held lock would let a second holder lock a
fresh inode. The collector renames a target to a tombstone before deleting
it, so a crash never leaves a partial tree at a reusable coordinate.

The collector retires for two reasons: the leased checkout is gone, or a
measured shortfall needs the least recently used unleased targets. A record
whose target is already gone (a ghost) goes first, at zero bytes. A live
lease is never retired. Recent use protects an unleased target, except from a
refused admission's own floor (``refusal_bytes``): a refusal ends the run that
asked, and a rebuild costs less than that run. No name glob selects a target (I6).

Invariants:
  I1. Only this module reads or writes ``target/.molt-artifacts``.
  I2. The anchor depends only on the root's path, device and ownership.
  I3. Retirement happens only under the record's exclusive lock.
  I4. Only producers move last use; the collector never does.
  I5. Nothing here calls a refusing capacity admission.
  I6. Candidates come from records and Cargo's own marker files, never names.
  I7. DRY_RUN and APPLY share one decision; DRY_RUN writes nothing.
"""

from __future__ import annotations

import atexit
import hashlib
import heapq
import json
import os
import re
import secrets
import stat
import sys
import threading
import time
import tomllib
from collections.abc import Callable, Generator, Iterable, Mapping
from contextlib import ExitStack, contextmanager, suppress
from dataclasses import dataclass, replace
from enum import Enum
from pathlib import Path, PurePosixPath
from typing import TYPE_CHECKING, Literal, NewType

if TYPE_CHECKING:
    from molt.file_locks import _FileLockHandle

INDEX_DIRNAME = ".molt-artifacts"
_INDEX_VERSION = "v1"
INDEX_SCHEMA: Literal["molt.artifact-record.v1"] = "molt.artifact-record.v1"
_MAX_RECORD_BYTES = 8192
ArtifactKind = Literal["cargo-target"]
ArtifactKey = NewType("ArtifactKey", str)
# Cargo writes one of these into every target directory it creates; profile
# directories inside a target carry neither.
CARGO_TARGET_MARKERS = (".rustc_info.json", "CACHEDIR.TAG")
# Last-use stamps resolve to the hour elsewhere; two hours covers the gap
# between an admission and Cargo's first write (checkout_state.PROTECTION_WINDOW_S).
PROTECTION_WINDOW_S = 2 * 3600.0
# An LRU retirement must raise measured free space by at least this share of
# its size, or the pass stops: below it the volume does not return the space.
_MIN_RETIREMENT_GAIN = 0.1

# Deletes a tombstone below its root: (tombstone, root, the target it was)
# -> (deleted, error). Callers that time each deletion pass their own; the
# default is `molt.file_deletion.delete_path`.
Deleter = Callable[[Path, Path, Path], tuple[bool, str | None]]


class RetireReason(Enum):
    GHOST = "ghost"
    OWNER_GONE = "owner-gone"
    LRU_SHORTFALL = "lru-shortfall"
    # Recently used but unleased, retired only to meet a refused admission.
    REFUSAL_SHORTFALL = "refusal-shortfall"


class KeepReason(Enum):
    RECORD_HELD = "record-held"
    RUN_OWNED = "run-owned"
    BUILD_LOCK_HELD = "lock-held"
    PROTECTED = "protected"
    RECENT_USE = "recent-use"
    LIVE_LEASE = "live-lease"
    OTHER_DEVICE = "other-device"
    NOT_NEEDED = "not-needed"
    DELETE_FAILED = "delete-failed"


# A kept target that never stood between an admission and its bytes.
_UNBLOCKING = frozenset({None, KeepReason.NOT_NEEDED, KeepReason.OTHER_DEVICE})


class CollectMode(Enum):
    ELIGIBILITY = "eligibility"
    DRY_RUN = "dry-run"
    APPLY = "apply"


@dataclass(frozen=True, slots=True)
class ArtifactIndex:
    anchor: Path

    @property
    def directory(self) -> Path:
        # Inside the Cargo-target container: the storage authority's
        # ``cargo-target`` claim covers it on the artifact and hot roots.
        return self.anchor / "target" / INDEX_DIRNAME / _INDEX_VERSION

    def record_path(self, key: ArtifactKey) -> Path:
        return self.directory / "records" / f"{key}.json"

    def lock_path(self, key: ArtifactKey) -> Path:
        return self.directory / "locks" / f"{key}.lock"

    def run_owner_lock_path(self, key: ArtifactKey) -> Path:
        """The lock one queue run holds for its whole life (``hold_run``)."""
        return self.directory / "run-owners" / f"{key}.lock"

    @property
    def tombstones(self) -> Path:
        """Where the collector renames a target before deleting it."""
        return self.directory / "tombstones"


@dataclass(frozen=True, slots=True)
class ArtifactRecord:
    index: ArtifactIndex
    kind: ArtifactKind
    relative: PurePosixPath
    lease: Path | None

    @property
    def key(self) -> ArtifactKey:
        return artifact_key(self.kind, self.relative)

    @property
    def path(self) -> Path:
        return self.index.anchor.joinpath(*self.relative.parts)


@dataclass(frozen=True, slots=True)
class Decision:
    record: ArtifactRecord
    last_use: float
    adopted: bool
    reason: RetireReason | KeepReason
    size_bytes: int = 0
    error: str | None = None

    @property
    def retire(self) -> RetireReason | None:
        return self.reason if isinstance(self.reason, RetireReason) else None

    @property
    def keep(self) -> KeepReason | None:
        return self.reason if isinstance(self.reason, KeepReason) else None

    def row(self) -> dict[str, object]:
        return {
            "action": "retire" if self.retire is not None else "keep",
            "reason": self.reason.value,
            "bytes": self.size_bytes,
            "last_use": self.last_use,
            "lease": None if self.record.lease is None else str(self.record.lease),
            "adopted": self.adopted,
            "path": str(self.record.path),
        }


@dataclass(frozen=True, slots=True)
class CollectionReport:
    mode: CollectMode
    decisions: tuple[Decision, ...]
    free_before: int
    free_after: int
    blocking: Decision | None
    # Record files that name no target coordinate; left in place, reported.
    invalid_records: tuple[Path, ...] = ()
    # The retirement after which the LRU pass stopped because the measured
    # free space barely moved (APFS snapshots, clone-shared blocks).
    stall: Mapping[str, object] | None = None
    pending_tombstones: bool = False

    @property
    def retired_bytes(self) -> int:
        return sum(d.size_bytes for d in self.decisions if d.retire is not None)

    def outcome(self) -> dict[str, object]:
        return {
            "mode": self.mode.value,
            "retired": sum(1 for d in self.decisions if d.retire is not None),
            "retired_bytes": self.retired_bytes,
            "free_before": self.free_before,
            "free_after": self.free_after,
            "blocking": None if self.blocking is None else self.blocking.row(),
            "invalid_records": [str(path) for path in self.invalid_records],
            "stall": None if self.stall is None else dict(self.stall),
        }

    def refusal(self) -> dict[str, object]:
        """The outcome for a refused admission, including each blocking lease.

        A kept target's size is unknown unless the collector measured it.
        """
        held = [
            {**d.row(), "bytes": d.size_bytes or None}
            for d in self.decisions
            if d.retire is None and d.keep not in _UNBLOCKING
        ]
        return {**self.outcome(), "kept": held}


def artifact_key(kind: ArtifactKind, relative: PurePosixPath) -> ArtifactKey:
    digest = hashlib.sha256(f"{kind}\0{relative.as_posix()}".encode()).hexdigest()
    return ArtifactKey(digest[:32])


_LOCK_DIR = ("target", INDEX_DIRNAME, _INDEX_VERSION, "locks")
_LOCK_NAME = re.compile(r"[0-9a-f]{32}\.lock")


def is_record_lock_file(path: Path) -> bool:
    """Recognize an empty record lock that `ArtifactIndex.lock_path` names.

    An exec handoff carries these with the use's other shared locks.
    """
    if (
        _LOCK_NAME.fullmatch(path.name) is None
        or path.parent.parts[-len(_LOCK_DIR) :] != _LOCK_DIR
    ):
        return False
    try:
        found = path.lstat()
    except OSError:
        return False
    return stat.S_ISREG(found.st_mode) and found.st_size == 0


def _real_spelling(path: Path) -> Path:
    """The on-disk spelling of existing ``path``.

    Links resolve, and on a case-insensitive volume each name takes the
    spelling its directory stores, so one target has one record key however
    a caller spells it. Darwin's ``realpath`` keeps the caller's case;
    ``F_GETPATH`` returns the kernel's name. Elsewhere ``realpath`` does both.
    """
    if sys.platform == "darwin":
        import fcntl

        descriptor = os.open(path, os.O_RDONLY)
        try:
            raw = fcntl.fcntl(descriptor, fcntl.F_GETPATH, bytes(1024))
        finally:
            os.close(descriptor)
        return Path(os.fsdecode(raw.rstrip(b"\0")))
    return Path(os.path.realpath(path))


def _canonical_path(path: Path) -> Path:
    """``path`` with its existing part in its on-disk spelling; the missing
    tail (a target not yet created) keeps the caller's names."""
    current = Path(os.path.abspath(path))
    missing: list[str] = []
    while not os.path.lexists(current):
        if current.parent == current:
            return Path(os.path.abspath(path))
        missing.append(current.name)
        current = current.parent
    try:
        real = _real_spelling(current)
    except OSError:
        real = current
    return real.joinpath(*reversed(missing))


def index_for(root: Path) -> ArtifactIndex | None:
    """The index of artifact root ``root``, kept inside that root (I2).

    The index lives on the volume of the artifacts it records, and only a
    collector that visits ``root`` reads it, so a test's or another root's
    records never enter a decision. A Git checkout has no index: a target
    inside a checkout belongs to that checkout.
    """
    try:
        resolved = _real_spelling(root)
    except OSError:
        return None
    if not resolved.is_dir() or (resolved / ".git").exists():
        return None
    return ArtifactIndex(resolved)


def indexed_target(path: Path) -> tuple[Path, Path] | None:
    """``(target, root)`` when ``path`` is a Cargo target under an artifact
    root, or a pinned session inside one; None otherwise.

    The coordinates are the managed container ``<root>/target/checkouts/<n>``
    (``custody_layout.storage_rule("cargo-target")``) and a hand-chosen
    ``<root>/target/<n>``. A session target ``<t>/sessions/<s>`` uses ``t``.
    Both come back in their on-disk spelling (``_canonical_path``).
    """
    resolved = _canonical_path(path)
    if resolved.parent.name == "sessions":
        resolved = resolved.parent.parent
    if resolved.name.startswith(".") or resolved.name in {"checkouts", "sessions"}:
        return None
    parent = resolved.parent
    if parent.name == "checkouts" and parent.parent.name == "target":
        return resolved, parent.parent.parent
    if parent.name == "target":
        return resolved, parent.parent
    return None


def _relative(index: ArtifactIndex, target: Path) -> PurePosixPath | None:
    try:
        return PurePosixPath(
            _canonical_path(target).relative_to(index.anchor).as_posix()
        )
    except ValueError:
        return None


def _located_relative(index: ArtifactIndex, target: Path) -> PurePosixPath:
    """The relative path of a target ``indexed_target`` located under the
    index's root. Both use the on-disk spelling, so a miss means the root
    moved under the caller: hold nothing silently, fail."""
    relative = _relative(index, target)
    if relative is None:
        raise RuntimeError(
            f"Cargo target {target} lies outside its artifact index {index.anchor}"
        )
    return relative


def _valid_relative(relative: PurePosixPath) -> bool:
    """Whether ``relative`` names a Cargo target coordinate below an index
    anchor: ``target/checkouts/<n>`` or ``target/<n>`` (``indexed_target``)."""
    parts = relative.parts
    if len(parts) == 3 and parts[:2] == ("target", "checkouts"):
        leaf = parts[2]
    elif len(parts) == 2 and parts[0] == "target":
        leaf = parts[1]
    else:
        return False
    return not leaf.startswith(".") and leaf not in {"checkouts", "sessions"}


@contextmanager
def _run_owner_lock(
    index: ArtifactIndex, key: ArtifactKey
) -> Generator[_FileLockHandle | None]:
    """The run-owner lock taken without waiting; None while a run owns it."""
    from molt.file_locks import _release_file_lock, _try_acquire_file_lock

    lock = index.run_owner_lock_path(key)
    lock.parent.mkdir(parents=True, exist_ok=True)
    handle = _try_acquire_file_lock(lock)
    try:
        yield handle
    finally:
        if handle is not None:
            _release_file_lock(handle)


def _default_delete(path: Path, root: Path, _was: Path) -> tuple[bool, str | None]:
    from molt.file_deletion import delete_path

    return delete_path(path, owning_root=root)


def _has_pending_tombstones(index: ArtifactIndex) -> bool:
    """Observe a sweepable directory on this volume without walking it."""
    from molt.file_deletion import owned_leaf

    try:
        directory = owned_leaf(index.tombstones, index.anchor)
        if directory.is_symlink():
            return False
        device = index.anchor.stat().st_dev
        with os.scandir(directory) as entries:
            for entry in entries:
                try:
                    info = entry.stat(follow_symlinks=False)
                except FileNotFoundError:
                    continue
                if info.st_dev == device and stat.S_ISDIR(info.st_mode):
                    return True
    except (OSError, ValueError):
        pass
    return False


def _sweep_tombstones(index: ArtifactIndex, root: Path, delete: Deleter) -> None:
    """Delete what a crashed retirement left: nothing names a tombstone."""
    try:
        stones = sorted(index.tombstones.iterdir())
    except OSError:
        return
    for stone in stones:
        delete(stone, root, stone)


def _take_record_lock(
    index: ArtifactIndex, key: ArtifactKey, *, shared: bool, wait: bool
) -> _FileLockHandle | None:
    from molt.file_locks import _acquire_file_lock, _try_acquire_file_lock, lock_wait_s
    from molt.input_report import acquiring_artifact_lock

    lock = index.lock_path(key)
    with acquiring_artifact_lock(lock):
        if not wait:
            return _try_acquire_file_lock(lock, shared=shared)
        return _acquire_file_lock(
            lock,
            timeout_s=lock_wait_s(),
            timeout_message=f"artifact record lock {lock} stayed held",
            shared=shared,
        )


@contextmanager
def _record_lock(
    index: ArtifactIndex, key: ArtifactKey, *, shared: bool, wait: bool
) -> Generator[_FileLockHandle | None]:
    from molt.file_locks import _release_file_lock

    handle = _take_record_lock(index, key, shared=shared, wait=wait)
    try:
        yield handle
    finally:
        if handle is not None:
            _release_file_lock(handle)


class _AlreadyRegistered(Exception):
    """The destination already holds a record. Its lease remains unverified."""


def _write_record(
    index: ArtifactIndex,
    kind: ArtifactKind,
    relative: PurePosixPath,
    lease: Path | None,
    used_at: float,
) -> ArtifactRecord:
    """Create a record under the shared lock. Only its first writer succeeds."""
    from molt.exact_json import encode_exact
    from molt.file_publication import atomic_write_bytes, durable_publish_exclusive

    record = ArtifactRecord(index, kind, relative, lease)
    path = index.record_path(record.key)
    try:
        existing = path.lstat()
    except FileNotFoundError:
        pass
    else:
        if stat.S_ISREG(existing.st_mode):
            raise _AlreadyRegistered
        raise FileExistsError(path)

    raced = False

    def publish(staged: Path, destination: Path) -> None:
        nonlocal raced
        from molt.input_report import report_build_stage

        report_build_stage(staged)
        # A user may stamp the winner as soon as it appears. Backdate only
        # the private inode, before another process can observe or touch it.
        os.utime(staged, (used_at, used_at))
        try:
            durable_publish_exclusive(staged, destination)
        except FileExistsError:
            if not stat.S_ISREG(destination.lstat().st_mode):
                raise
            # A private stage still needs cleanup. Let cleanup errors surface.
            raced = True

    payload = {
        "schema": INDEX_SCHEMA,
        "kind": kind,
        "path": relative.as_posix(),
        "lease": None if lease is None else str(lease),
    }
    atomic_write_bytes(path, encode_exact(payload), replace=publish)
    if raced:
        raise _AlreadyRegistered
    return record


def record_artifact(
    target: Path,
    *,
    root: Path,
    lease: Path | None,
    used_at: float,
) -> Path | None:
    """Register a target and return its record path, or None outside the index.

    Producers need only the coordinate. Reading a previous lease would turn
    its changing last-use stamp into an observed compiler input. A consumer
    that needs ownership must validate the actual winner of publication.
    """
    index = index_for(root)
    if index is None or (relative := _relative(index, target)) is None:
        return None
    key = artifact_key("cargo-target", relative)
    with _record_lock(index, key, shared=True, wait=True):
        with suppress(_AlreadyRegistered):
            _write_record(index, "cargo-target", relative, lease, used_at)
        return index.record_path(key)


def touch_artifact(target: Path, *, root: Path, at: float | None = None) -> None:
    """Stamp the record, or the Cargo directory until first publication."""
    index = index_for(root)
    relative = None if index is None else _relative(index, target)
    if index is not None and relative is not None and _valid_relative(relative):
        _touch_use(
            index.record_path(artifact_key("cargo-target", relative)),
            index.anchor / relative,
            at,
        )


def _touch_use(record: Path, target: Path, at: float | None = None) -> None:
    times = None if at is None else (at, at)

    def stamp(path: Path) -> None:
        if os.utime in os.supports_follow_symlinks:
            os.utime(path, times, follow_symlinks=False)
        else:
            from molt.file_publication import is_link_like

            if not is_link_like(path):
                os.utime(path, times)

    try:
        stamp(record)
    except FileNotFoundError:
        # An entire use can finish while the first record is staged.
        # The exclusive recheck already observes a Cargo directory's mtime.
        if _is_cargo_target(target):
            with suppress(FileNotFoundError):
                stamp(target)


@contextmanager
def artifact_use(paths: Iterable[Path]) -> Generator[tuple[_FileLockHandle, ...]]:
    """Hold shared use of each indexed Cargo target that ``paths`` name.

    ``molt.checkout_state.checkout_state_use`` enters this for every root a
    command, build or child process uses, so the collector's exclusive lock
    fails while the use lasts (I3). Use is touched at start and at end (I4).
    It yields the held handles, so an exec handoff transfers them with the
    use's other locks.
    """
    targets = {
        located for path in paths if (located := indexed_target(path)) is not None
    }
    held: dict[tuple[Path, ArtifactKey], tuple[ArtifactIndex, Path]] = {}
    for target, root in sorted(targets):
        if (index := index_for(root)) is not None:
            key = artifact_key("cargo-target", _located_relative(index, target))
            held[index.anchor, key] = index, target
    with ExitStack() as stack:
        handles: list[_FileLockHandle] = []
        for (_, key), (index, target) in sorted(held.items()):
            handle = stack.enter_context(
                _record_lock(index, key, shared=True, wait=True)
            )
            if handle is not None:
                handles.append(handle)
            record = index.record_path(key)
            _touch_use(record, target)
            stack.callback(_touch_use, record, target)
        yield tuple(handles)


@contextmanager
def exclusive_artifact_use(path: Path) -> Generator[bool]:
    """Hold the record lock of the Cargo target ``path`` names exclusively.

    Yields True while no use holds it: every canonical launch and every
    checkout-state use of the target or of a pinned session inside it holds
    it shared (I3). This is the one lock for work inside a target, such as
    retiring a superseded layout; False when a use holds it or ``path`` is
    no indexed target.
    """
    located = indexed_target(path)
    index = None if located is None else index_for(located[1])
    if located is None or index is None:
        yield False
        return
    key = artifact_key("cargo-target", _located_relative(index, located[0]))
    with _record_lock(index, key, shared=False, wait=False) as handle:
        yield handle is not None


_HELD: dict[tuple[Path, ArtifactKey], tuple[_FileLockHandle, Path, Path]] = {}
_HELD_GUARD = threading.Lock()


def _touch_held() -> None:
    with _HELD_GUARD:
        held = list(_HELD.values())
    for _, record, target in held:
        with suppress(OSError):
            _touch_use(record, target)


def hold_artifact_use(cargo_target: Path, *, lease: Path | None) -> None:
    """Hold the record of the target ``cargo_target`` names for this process.

    The canonical Cargo admission calls this before it admits capacity. The
    shared lock stays held until the process exits, so the collector cannot
    retire a target a launched job still uses; use is touched now and again
    at exit. A path that is not an indexed coordinate holds nothing. Only
    the owner's launch (``lease`` set) creates the record; a launch into
    another project's target holds and touches, and the collector adopts a
    target nobody recorded.
    """
    from molt.file_locks import _release_file_lock

    located = indexed_target(cargo_target)
    index = None if located is None else index_for(located[1])
    if located is None or index is None:
        return
    target = located[0]
    relative = _located_relative(index, target)
    key = artifact_key("cargo-target", relative)
    record = index.record_path(key)
    with _HELD_GUARD:
        new = (index.anchor, key) not in _HELD
        handle = _take_record_lock(index, key, shared=True, wait=True) if new else None
        try:
            # An earlier borrow may hold the lock without publishing a lease.
            if lease is not None:
                with suppress(_AlreadyRegistered):
                    _write_record(index, "cargo-target", relative, lease, time.time())
            _touch_use(record, target)
            if handle is not None:
                if not _HELD:
                    atexit.register(_touch_held)
                _HELD[index.anchor, key] = handle, record, target
        except BaseException:
            if handle is not None:
                _release_file_lock(handle)
            raise


@dataclass(frozen=True, slots=True)
class RunHold:
    """One queue run's ownership of a target: its run-owner lock.

    ``existed`` says whether the target existed when the run took the lock.
    ``inherited_fd`` is the descriptor to pass to the command (``pass_fds``)
    so every descendant that keeps it keeps the run's ownership (POSIX);
    None on Windows, where it is not passed.
    """

    handle: _FileLockHandle
    target: Path
    root: Path
    existed: bool
    inherited_fd: int | None


def hold_run(cargo_target: Path, *, timeout_s: float) -> RunHold | None:
    """Own the target for one queue run, waiting up to ``timeout_s``.

    Two locks, two meanings. The record lock means "in use": every reader
    shares it and only the collector takes it exclusive. The run-owner lock
    means "one queue run owns this target": the run holds it exclusive for
    its whole life and passes the same descriptor to its command, so a
    survivor that inherited it keeps the target owned. The collector skips a
    run-owned target. Under the run-owner lock this records the target and
    writes its last use. Raises ``FileLockTimeout`` when another owner
    outlasts ``timeout_s``; None when the path is not an indexed coordinate.
    """
    from molt.file_locks import _acquire_file_lock, _release_file_lock

    located = indexed_target(cargo_target)
    index = None if located is None else index_for(located[1])
    if located is None or index is None:
        return None
    target, root = located
    lock = index.run_owner_lock_path(
        artifact_key("cargo-target", _located_relative(index, target))
    )
    lock.parent.mkdir(parents=True, exist_ok=True)
    handle = _acquire_file_lock(
        lock,
        timeout_s=timeout_s,
        timeout_message=f"Cargo target {target} is owned by another run",
    )
    try:
        existed = target.is_dir()
        record_artifact(target, root=root, lease=None, used_at=time.time())
        touch_artifact(target, root=root)
        inherited_fd = handle.file.fileno() if os.name == "posix" else None
        return RunHold(handle, target, root, existed, inherited_fd)
    except BaseException:
        _release_file_lock(handle)
        raise


def release_run(hold: RunHold) -> None:
    """Write last use, then close this process's descriptor without
    unlocking it: a descendant that inherited it keeps the target owned
    until it exits."""
    from molt.file_locks import _release_file_lock

    try:
        touch_artifact(hold.target, root=hold.root)
    finally:
        _release_file_lock(hold.handle, unlock=False)


def _read_record(index: ArtifactIndex, path: Path) -> ArtifactRecord | None:
    from molt.exact_json import ExactJsonError, read_exact

    try:
        value = read_exact(path, max_bytes=_MAX_RECORD_BYTES, label="artifact record")
    except (OSError, ExactJsonError, ValueError, RecursionError):
        return None
    if not isinstance(value, dict) or set(value) != {"schema", "kind", "path", "lease"}:
        return None
    relative, lease = value["path"], value["lease"]
    if (
        value["schema"] != INDEX_SCHEMA
        or value["kind"] != "cargo-target"
        or not isinstance(relative, str)
        or not _valid_relative(PurePosixPath(relative))
        or not (lease is None or (isinstance(lease, str) and Path(lease).is_absolute()))
    ):
        return None
    record = ArtifactRecord(
        index,
        "cargo-target",
        PurePosixPath(relative),
        None if lease is None else Path(lease),
    )
    return record if path.name == f"{record.key}.json" else None


def recorded_lease(target: Path, root: Path) -> Path | None:
    """The leasing checkout the record of ``target`` under ``root`` names.

    The record is the one owner authority of a Cargo target; no owner file
    inside the target duplicates it.
    """
    index = index_for(root)
    relative = None if index is None else _relative(index, target)
    if index is None or relative is None:
        return None
    record = _read_record(
        index, index.record_path(artifact_key("cargo-target", relative))
    )
    return None if record is None else record.lease


def read_records(index: ArtifactIndex) -> tuple[ArtifactRecord, ...]:
    """Every valid record of ``index``; a malformed file is left in place."""
    return _scan_records(index)[0]


def _scan_records(
    index: ArtifactIndex,
) -> tuple[tuple[ArtifactRecord, ...], tuple[Path, ...]]:
    """The valid records and the record files that are not valid.

    A record is valid only if it names a target coordinate below the anchor
    (``_valid_relative``): a corrupt or foreign file never names the target
    container, the index or another root. Invalid files stay in place and
    are reported; nothing retires because of them.
    """
    try:
        entries = sorted((index.directory / "records").glob("*.json"))
    except OSError:
        return (), ()
    valid: list[ArtifactRecord] = []
    invalid: list[Path] = []
    for path in entries:
        record = _read_record(index, path)
        if record is None:
            invalid.append(path)
        else:
            valid.append(record)
    return tuple(valid), tuple(invalid)


def _last_activity(record: ArtifactRecord) -> float:
    """Last use of a recorded target: its record or its own activity, newer.

    A read only; the collector never writes last use (I4).
    """
    used = _last_use(record)
    if os.path.lexists(record.path):
        used = max(used, _observed_activity(record.path))
    return used


def _last_use(record: ArtifactRecord) -> float:
    try:
        return record.index.record_path(record.key).stat().st_mtime
    except OSError:
        return 0.0


def _is_cargo_target(path: Path) -> bool:
    return not path.is_symlink() and any(
        (path / marker).is_file() for marker in CARGO_TARGET_MARKERS
    )


def _unrecorded_targets(
    index: ArtifactIndex, records: Iterable[ArtifactRecord]
) -> list[Path]:
    root = index.anchor
    known = {record.path for record in records}
    found: list[Path] = []
    for container in (root / "target" / "checkouts", root / "target"):
        try:
            children = sorted(container.iterdir())
        except OSError:
            continue
        found.extend(
            child
            for child in children
            if child not in known
            and indexed_target(child) == (child, root)
            and _is_cargo_target(child)
            # A rejected or newly published record still owns its coordinate.
            and not os.path.lexists(
                index.record_path(
                    artifact_key("cargo-target", PurePosixPath(child.relative_to(root)))
                )
            )
        )
    return found


def cargo_targets(root: Path) -> tuple[Path, ...]:
    """Every present Cargo target of artifact root ``root``: recorded ones and
    the ones adoption would record (I6). Readers that work inside targets
    (toolchain partitions, quarantine, superseded layouts) enumerate here."""
    index = index_for(root)
    if index is None:
        return ()
    records = read_records(index)
    recorded = (record.path for record in records if record.path.is_dir())
    return (*recorded, *_unrecorded_targets(index, records))


def is_cargo_target(path: Path, root: Path) -> bool:
    """Whether ``path`` is one of ``root``'s Cargo targets (not a session)."""
    return indexed_target(path) == (_canonical_path(path), root) and (
        _is_cargo_target(path)
        or (
            (index := index_for(root)) is not None
            and (relative := _relative(index, path)) is not None
            and index.record_path(artifact_key("cargo-target", relative)).is_file()
        )
    )


def _adopted_lease(target: Path) -> Path | None:
    from molt.checkout_state import read_checkout_owner

    owner = read_checkout_owner(target)
    return owner.path if owner is not None and owner.kind == "cargo-target" else None


def _observed_activity(target: Path) -> float:
    from molt.checkout_state import LAST_USE_STAMP, newest_activity_mtime

    newest = newest_activity_mtime(target)
    for session in _directories(target / "sessions"):
        newest = max(newest, newest_activity_mtime(session))
    try:
        newest = max(newest, (target / LAST_USE_STAMP).stat().st_mtime)
    except OSError:
        pass
    return newest


def _directories(parent: Path) -> list[Path]:
    try:
        return [p for p in parent.iterdir() if p.is_dir() and not p.is_symlink()]
    except OSError:
        return []


def _lock_file_held(lock: Path) -> bool:
    from molt.file_locks import _release_file_lock, _try_acquire_file_lock

    try:
        handle = _try_acquire_file_lock(lock, create=False)
    except FileNotFoundError:
        return False
    except OSError:
        return True  # Unreadable custody cannot authorize retirement.
    if handle is None:
        return True
    _release_file_lock(handle)
    return False


# Locks a live user holds under a reclaimable root. Cargo locks each profile
# directory (`<target>/debug/.cargo-lock`, `<target>/<triple>/<profile>/...`),
# not the target root, and a pinned session builds below its checkout target;
# build control holds its build, diff and daemon-suite owner locks.
# RuntimeCargoPlan pins intermediates under .molt-toolchains/<digest>.
# Supported Cargo releases hold .cargo-lock or .cargo-build-lock there; a
# check can hold its intermediate lock without a final-output exclusive lock.
_CARGO_LOCKS = (".cargo-lock", ".cargo-build-lock", ".cargo-artifact-lock")
_PROFILE_LOCK_PATTERNS = tuple(
    prefix + lock
    for lock in _CARGO_LOCKS
    for prefix in (
        "",
        "*/",
        "*/*/",
        "sessions/*/*/",
        "sessions/*/*/*/",
        ".molt-toolchains/*/*/",
        ".molt-toolchains/*/*/*/",
        "sessions/*/.molt-toolchains/*/*/",
        "sessions/*/.molt-toolchains/*/*/*/",
    )
)
_UNIT_LOCK_PATTERNS = (*_PROFILE_LOCK_PATTERNS, "diff_run.lock", "build_locks/*.lock")
BUILD_LOCK_PATTERNS = (
    *_UNIT_LOCK_PATTERNS,
    "backend_daemon/suite-leases/*/owner.lock",
    "backend_daemon/suite-leases/v3/*/owner.lock",
)


_TEST_ARTIFACT_NAME = re.compile(r"([0-9a-f]{1,8})-[0-9a-f]{1,16}")


def _retire_dead_test_artifacts(target: Path, delete: Deleter) -> int:
    """Remove kept Rust test outputs whose creating process is dead.

    runtime/test_support/cargo_test_artifact_directory.rs places them at
    ``<profile>/build/<package>/<hash>/out/molt-test-artifacts/<pid>-<seq>``
    (hex; beside the test image in Cargo's build-dir layout) and removes a
    passing test's directory itself. Failures and crashes leave theirs here.
    The profile directories are the ones whose Cargo locks
    ``BUILD_LOCK_PATTERNS`` already lists; nothing else is walked. A live or
    unprovable pid keeps its directory. Returns the number removed.
    """
    from molt.process_model import pid_alive

    removed = 0
    for pattern in BUILD_LOCK_PATTERNS:
        if not pattern.endswith(".cargo-lock"):
            continue
        for lock in target.glob(pattern):
            for root in lock.parent.glob("build/*/*/out/molt-test-artifacts"):
                try:
                    names = os.listdir(root)
                except OSError:
                    continue
                for name in names:
                    match = _TEST_ARTIFACT_NAME.fullmatch(name)
                    try:
                        if match is None or pid_alive(int(match[1], 16)):
                            continue
                    except OSError:
                        continue
                    if delete(root / name, root, root / name)[0]:
                        removed += 1
    return removed


def build_lock_held(path: Path) -> bool:
    """True if a process now HOLDS a build lock under ``path``.

    We probe by attempting a NON-BLOCKING lock ourselves; if the OS says the
    region is already locked, a live user owns the dir. This reads a lock -- it
    never touches any process. Absent/unlocked/unprobeable -> False (the idle
    gate and last use remain the primary liveness signal).
    """
    for pattern in BUILD_LOCK_PATTERNS:
        for lock in path.glob(pattern):
            if lock.is_file() and not lock.is_symlink() and region_locked(lock):
                return True
    return False


def _hold_build_locks(
    stack: ExitStack,
    path: Path,
    roots: Iterable[Path],
    *,
    profiles: set[Path] | None = None,
) -> bool:
    """Take every build lock under ``path`` and its build control exclusively,
    held by ``stack``; False (holding nothing more) when a live user has one.

    Cargo locks with ``flock``/``LockFileEx``, the primitive
    ``molt.file_locks`` uses, so holding the lock blocks a Cargo that starts
    later until the lock is released.
    """
    from molt.checkout_state import target_build_control_dirs
    from molt.file_locks import _release_file_lock, _try_acquire_file_lock

    # A suite owner protects its build control and a whole-target move.
    # It cannot write rustc units: those need the shared artifact hold and
    # a Cargo profile lock. Never open every historic suite for a unit move.
    places = (path, *target_build_control_dirs(path, tuple(roots)))
    patterns = BUILD_LOCK_PATTERNS if profiles is None else _UNIT_LOCK_PATTERNS
    for place in places:
        for pattern in patterns:
            for lock in place.glob(pattern):
                if not lock.is_file() or lock.is_symlink():
                    continue
                try:
                    handle = _try_acquire_file_lock(lock, create=False)
                except FileNotFoundError:
                    continue
                except OSError:
                    return False  # Unreadable custody cannot authorize retirement.
                if handle is None:
                    return False
                stack.callback(_release_file_lock, handle)
                if (
                    profiles is not None
                    and place == path
                    and lock.name == ".cargo-build-lock"
                ):
                    profiles.add(lock.parent)
    return True


@dataclass(frozen=True, slots=True)
class CargoUnit:
    """A complete rustc unit in Cargo's locked build directory (HF-1047)."""

    path: Path
    family: tuple[str, int, int, int, int]
    last_use_ns: int
    inode: int

    @classmethod
    def read(cls, path: Path, profile: Path, device: int) -> CargoUnit | None:
        # Build scripts own arbitrary generated trees. Only rustc leaves a
        # flat, self-addressed output set and a matching CheckDepInfo record.
        if not re.fullmatch("[0-9a-f]{16}", path.name):
            return None
        try:
            info = path.lstat()
            if not stat.S_ISDIR(info.st_mode) or info.st_dev != device:
                return None
            with os.scandir(path) as entries:
                dirs = {entry.name: entry for entry in entries}
            if dirs.keys() != {"fingerprint", "out"}:
                return None
            for directory in dirs.values():
                meta = directory.stat(follow_symlinks=False)
                if not stat.S_ISDIR(meta.st_mode) or meta.st_dev != device:
                    return None
            with os.scandir(dirs["fingerprint"].path) as entries:
                files = {entry.name: entry for entry in entries}
            (record,) = (name for name in files if name.endswith(".json"))
            role = record[:-5]
            if not re.fullmatch(
                r"(?:test-)?(?:lib|bin|integration-test|example|bench)-[\w-]+", role
            ):
                return None
            dep = "dep-" + role
            expected = {role, dep, record, "invoked.timestamp"}
            if files.keys() - {"output-" + role} != expected:
                return None
            used = info.st_mtime_ns
            for name, entry in files.items():
                meta = entry.stat(follow_symlinks=False)
                if not stat.S_ISREG(meta.st_mode) or meta.st_dev != device:
                    return None
                if name == role:
                    if meta.st_size != 16:
                        return None
                    used = max(used, meta.st_atime_ns)
                used = max(used, meta.st_mtime_ns)
            outputs = dep_files = 0
            with os.scandir(dirs["out"].path) as entries:
                for entry in entries:
                    name = entry.name
                    if not name.partition(".")[0].endswith(
                        "-" + path.name
                    ) or not re.fullmatch(r"[\w-]+(?:\.(?:d|rlib|rmeta|so|a))?", name):
                        return None
                    meta = entry.stat(follow_symlinks=False)
                    if not stat.S_ISREG(meta.st_mode) or meta.st_dev != device:
                        return None
                    outputs += 1
                    dep_files += name.endswith(".d")
                    used = max(used, meta.st_mtime_ns, meta.st_atime_ns)
            if outputs < 2 or dep_files != 1:
                return None
            # Never refresh Cargo's last-use observations during collection.
            size = files[record].stat(follow_symlinks=False).st_size
            if size > 256 * 1024:
                return None
            fd = os.open(
                files[record].path,
                os.O_RDONLY
                | getattr(os, "O_NOATIME", 0)
                | getattr(os, "O_NOFOLLOW", 0),
            )
            try:
                data = json.loads(os.read(fd, size))
            finally:
                os.close(fd)
            (local,) = data["local"]
            binding = local["CheckDepInfo"]
            relative = (
                f"{profile.name}/build/{path.parent.name}/{path.name}/fingerprint/{dep}"
            )
            if binding["fingerprint"] != "mtime" or binding["dep_info"] not in {
                relative,
                f"{profile.parent.name}/{relative}",
            }:
                return None
            identity = (
                data["target"],
                data["path"],
                data["profile"],
                data["compile_kind"],
            )
            if not all(type(field) is int for field in identity):
                return None
            return cls(path, (role, *identity), used, info.st_ino)
        except (OSError, ValueError, TypeError, KeyError):
            return None


def _unit_packages(
    profiles: set[Path], packages: set[str], target: Path, device: int
) -> Generator[Path]:
    from molt.file_deletion import owned_leaf

    for profile in profiles:
        # Sessions and toolchain partitions have separate lifetime owners.
        # Their locks still fence the target, but do not search inside them.
        relative = profile.relative_to(target)
        if relative.parts and relative.parts[0] in {"sessions", ".molt-toolchains"}:
            continue
        build = profile / "build"
        try:
            owned_leaf(build, target)
            meta = build.lstat()
            if not stat.S_ISDIR(meta.st_mode) or meta.st_dev != device:
                continue
            with os.scandir(build) as entries:
                for entry in entries:
                    if entry.name in packages and entry.is_dir(follow_symlinks=False):
                        if entry.stat(follow_symlinks=False).st_dev == device:
                            yield Path(entry.path)
        except (OSError, ValueError):
            continue


def _superseded_units(
    directories: Iterable[Path], device: int, cutoff: int
) -> Generator[CargoUnit]:
    """Read fingerprints on demand, in order of the earliest possible last use."""
    pending: list[tuple[int, Path]] = []
    packages_by_path: dict[Path, list[tuple[int, Path]]] = {}
    for directory in directories:
        try:
            with os.scandir(directory) as entries:
                units = sorted(
                    (
                        entry.stat(follow_symlinks=False).st_mtime_ns,
                        directory / entry.name,
                    )
                    for entry in entries
                    if entry.is_dir(follow_symlinks=False)
                    and re.fullmatch("[0-9a-f]{16}", entry.name)
                )
        except OSError:
            continue
        if len(units) > 1 and units[0][0] < cutoff:
            packages_by_path[directory] = units
            pending.extend(item for item in units if item[0] < cutoff)
    heapq.heapify(pending)

    # A test-heavy crate can have hundreds of different targets but just
    # one build of each. Group the directory entries by Cargo's marker name
    # before paying for any cold fingerprint contents. Names only exclude
    # candidates. Both sides still require complete validated records.
    roles: dict[Path, str] = {}
    siblings: dict[tuple[Path, str], list[Path]] = {}
    records: dict[Path, CargoUnit | None] = {}

    def read(path: Path) -> CargoUnit | None:
        if path not in records:
            records[path] = CargoUnit.read(path, path.parents[2], device)
        return records[path]

    # First encounter orders by the directory write, a lower bound. Requeue
    # at the actual last use if a read or a write to an output moved it.
    # An older sibling cannot have been retired as a newer witness: yields
    # are oldest first and the comparison is strict.
    newest: dict[tuple[Path, tuple[str, int, int, int, int]], int] = {}
    while pending:
        earliest, path = heapq.heappop(pending)
        directory = path.parent
        for _, sibling in packages_by_path.pop(directory, ()):
            fingerprint = sibling / "fingerprint"
            try:
                info = fingerprint.lstat()
                if not stat.S_ISDIR(info.st_mode) or info.st_dev != device:
                    continue
                with os.scandir(fingerprint) as entries:
                    (role,) = (e.name[:-5] for e in entries if e.name.endswith(".json"))
            except (OSError, ValueError):
                continue
            group = siblings.setdefault((directory, role), [])
            group.append(sibling)
            if len(group) > 1:
                roles[group[0]] = roles[sibling] = role
        if path not in roles:
            continue
        unexamined = siblings[directory, roles[path]]
        unit = read(path)
        if unit is None or unit.last_use_ns >= cutoff:
            continue
        if earliest < unit.last_use_ns:
            heapq.heappush(pending, (unit.last_use_ns, path))
            continue
        key = directory, unit.family
        while newest.get(key, 0) <= unit.last_use_ns and unexamined:
            witness = read(unexamined.pop())
            if witness is not None:
                found = directory, witness.family
                newest[found] = max(newest.get(found, 0), witness.last_use_ns)
        if newest.get(key, 0) > unit.last_use_ns:
            yield unit


# Each guest has two slots. Give proactive work 200 ms per slot plus the
# package already in progress. A shortfall must instead exhaust candidates.
_ADMISSION_UNIT_SLICE_S = 0.2


def _admission_units(
    record: ArtifactRecord,
    owner: _FileLockHandle,
    directories: Iterable[Path],
    device: int,
    cutoff: int,
    deadline: float,
) -> Generator[CargoUnit]:
    """Resume between complete packages while the host still has headroom.

    Only an ordering hint lives in the existing run-owner lock. A torn write
    or removed package changes the start point, never the deletion decision.
    Full recovery ignores this hint and merges all last-use queues.
    """
    lock = record.index.run_owner_lock_path(record.key)
    fd = owner.file.fileno()
    info = os.fstat(fd)
    if (
        not stat.S_ISREG(info.st_mode)
        or info.st_nlink != 1
        or not os.path.samestat(info, lock.lstat())
    ):
        return
    keys = sorted(
        (hashlib.sha256(os.fsencode(path.relative_to(record.path))).digest(), path)
        for path in directories
    )
    cursor = os.pread(fd, hashlib.sha256().digest_size, 0)
    start = next((i for i, (key, _) in enumerate(keys) if key > cursor), 0)
    for key, directory in keys[start:] + keys[:start]:
        yield from _superseded_units((directory,), device, cutoff)
        if time.monotonic() >= deadline:
            try:
                os.pwrite(fd, key, 0)
            except OSError as error:
                print(f"{lock}: could not retain package position ({error})")
            return


def retire_superseded_units(
    record: ArtifactRecord,
    cargo_lock: Path,
    *,
    admission_owner: _FileLockHandle | None,
    required_free_bytes: int,
    measure_free: Callable[[Path], int],
) -> int:
    """Under the slot, run-owner and exclusive record holds, retire oldest first."""
    from molt.file_deletion import owned_leaf

    root = record.index.anchor
    target = record.path
    free = measure_free(root)
    if (
        free >= required_free_bytes
        or record.lease is not None
        or apply_refusal((root,))
    ):
        return free
    started = time.monotonic()
    with cargo_lock.open("rb") as stream:
        packages = {
            row["name"]
            for row in tomllib.load(stream)["package"]
            if "source" not in row and re.fullmatch(r"[\w-]+", row["name"])
        }
    profiles: set[Path] = set()
    device = root.stat().st_dev
    cutoff = time.time_ns() - int(PROTECTION_WINDOW_S * 1e9)
    retired = 0
    with ExitStack() as stack:
        if not _hold_build_locks(stack, target, (root,), profiles=profiles):
            return free
        locked = time.monotonic()
        directories = _unit_packages(profiles, packages, target, device)
        units = (
            _superseded_units(directories, device, cutoff)
            if admission_owner is None
            else _admission_units(
                record,
                admission_owner,
                directories,
                device,
                cutoff,
                locked + _ADMISSION_UNIT_SLICE_S,
            )
        )
        lookup = 0.0
        while free < required_free_bytes:
            seeking = time.monotonic()
            unit = next(units, None)
            lookup += time.monotonic() - seeking
            if unit is None:
                break
            if CargoUnit.read(unit.path, unit.path.parents[2], device) != unit:
                continue
            tombstone = record.index.tombstones / f"{record.key}-{secrets.token_hex(8)}"
            try:
                owned_leaf(unit.path, root)
                tombstone.parent.mkdir(parents=True, exist_ok=True)
                owned_leaf(tombstone, root)
                os.rename(unit.path, tombstone)
            except (OSError, ValueError) as error:
                print(f"{unit.path}: retained ({error})")
                continue
            ok, error = _default_delete(tombstone, root, unit.path)
            if not ok:
                print(f"{unit.path}: deletion pending ({error})")
                break
            retired += 1
            free = measure_free(root)
    print(
        f"{target}: retired {retired} superseded Cargo units, "
        f"locks {locked - started:.3f}s, lookup {lookup:.3f}s, total {time.monotonic() - started:.3f}s"
    )
    return free


def target_lock_held(path: Path, roots: Iterable[Path]) -> bool:
    """True if a live user holds a lock under ``path`` or in its build control.

    A Cargo target's builds also lock the build control that it and each of
    its pinned sessions own, which lives outside the target, under each of
    ``roots``.
    """
    from molt.checkout_state import target_build_control_dirs

    return build_lock_held(path) or any(
        build_lock_held(control)
        for control in target_build_control_dirs(path, tuple(roots))
    )


def region_locked(lock: Path) -> bool:
    if not lock.is_file() or lock.is_symlink():
        return False
    try:
        handle = open(lock, "rb")
    except OSError:
        return True  # Unreadable custody cannot authorize retirement.
    try:
        if os.name == "nt":
            import msvcrt

            try:
                handle.seek(0)
                msvcrt.locking(handle.fileno(), msvcrt.LK_NBLCK, 1)
            except OSError:
                return True  # already locked by a live build
            else:
                # We got it -> nobody held it. Release immediately.
                try:
                    handle.seek(0)
                    msvcrt.locking(handle.fileno(), msvcrt.LK_UNLCK, 1)
                except OSError:
                    pass
                return False
        else:
            import fcntl

            try:
                fcntl.flock(handle.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
            except OSError:
                return True
            else:
                try:
                    fcntl.flock(handle.fileno(), fcntl.LOCK_UN)
                except OSError:
                    pass
                return False
    finally:
        try:
            handle.close()
        except OSError:
            pass


def allocated_bytes(root: Path) -> int:
    """Allocated bytes, without following links or traversing other volumes.

    Read each entry once. Windows needs lstat for the volume identity that
    DirEntry.stat omits.
    """
    from molt.file_publication import metadata_is_link_like
    from molt.path_custody import directory_walk_path

    try:
        info = root.lstat()
    except FileNotFoundError:
        return 0
    device = info.st_dev
    total = getattr(info, "st_blocks", (info.st_size + 511) // 512) * 512
    if not stat.S_ISDIR(info.st_mode) or metadata_is_link_like(info):
        return total
    stack = [os.fspath(directory_walk_path(root, info))]
    while stack:
        with os.scandir(stack.pop()) as entries:
            for entry in entries:
                info = (
                    os.lstat(entry.path)
                    if os.name == "nt"
                    else entry.stat(follow_symlinks=False)
                )
                if info.st_dev != device:
                    continue
                total += getattr(info, "st_blocks", (info.st_size + 511) // 512) * 512
                if stat.S_ISDIR(info.st_mode) and not metadata_is_link_like(info):
                    stack.append(entry.path)
    return total


def _owner_gone(lease: Path, root: Path) -> bool:
    from molt.checkout_state import CheckoutOwner, owner_is_absent

    return owner_is_absent(CheckoutOwner(lease, "cargo-target"), root)


class CollectionRefused(RuntimeError):
    """The collector refused to retire on a root it must not touch."""


def apply_refusal(
    roots: Iterable[Path], environ: Mapping[str, str] | None = None
) -> str | None:
    """Why APPLY must not run on ``roots`` in this process, or None.

    One authority decides: ``temporary_artifacts.storage_custody_refusal``.
    A process in a pytest tree, even a child started with a scrubbed
    environment, retires only inside its guard scratch lease (2026-12-06: a
    test child adopted 39 targets on a real volume).
    """
    from molt.temporary_artifacts import storage_custody_refusal

    return storage_custody_refusal(
        (_canonical_path(Path(root)) for root in roots),
        "artifact collector APPLY",
        environ,
        deleting=True,
    )


def collect_cargo_targets(
    roots: Iterable[Path],
    *,
    mode: CollectMode,
    required_free_bytes: int | None = None,
    retired_lease: Path | None = None,
    measure_free: Callable[[Path], int] | None = None,
    protected: Callable[[Path, Path | None], bool] | None = None,
    now: float | None = None,
    delete: Deleter | None = None,
    refusal_bytes: int | None = None,
) -> CollectionReport:
    """Retire ghosts and orphans, then the least recently used unleased
    targets until ``required_free_bytes`` is free on each index's volume.

    Explicit retirement addresses just the checkout's own key on each volume.
    It waives the age check only. Global maintenance owns adoption of unrelated
    targets, tombstone recovery and pruning of retained test files.

    ``refusal_bytes`` is a refused admission's floor. Below it, an unleased
    target in its recent-use window is a candidate too, oldest first; it is
    retired only while free space stays under that floor. Locks, run owners
    and protected paths still keep a target in use (2026-12-08..10: seven farm
    postsubmit runs ended 0.1-0.8 GB under the 25 GiB floor; e1e4aa6f15 kept
    two unleased slot targets of 18 and 26 GB as recent-use).

    Requires: no caller waits on a build admission (I5).
    Ensures: ELIGIBILITY and DRY_RUN are read-only. ELIGIBILITY reports
    reclaimable targets without walking them to estimate their size.
    APPLY deletes only decided targets, each under its exclusive record lock,
    the target first and its record after. Free space is measured again after
    each retirement; the LRU pass stops once it reaches the requirement.
    Raises: ``CollectionRefused`` when APPLY runs in a pytest process tree on
    a root outside that tree's temporary storage (``apply_refusal``); nothing
    for one record's failure, which is a decision row.
    """
    roots = tuple(roots)
    if mode is CollectMode.APPLY and (refusal := apply_refusal(roots)) is not None:
        raise CollectionRefused(refusal)
    moment = time.time() if now is None else now
    if measure_free is None:
        from molt.disk_capacity import _default_measure_free_bytes

        measure_free = _default_measure_free_bytes
    measure = measure_free
    # One index per anchor; the anchor is the root in its on-disk spelling,
    # and every record and adoption below is judged against it.
    indexes: dict[Path, ArtifactIndex] = {}
    for root in roots:
        index = index_for(root)
        if index is not None:
            indexes.setdefault(index.anchor, index)
    decisions: list[Decision] = []
    free_before = free_after = 0
    blocking: Decision | None = None
    invalid: list[Path] = []
    stall: Mapping[str, object] | None = None
    pending_tombstones = False
    for index in indexes.values():
        root = index.anchor
        # The same adoption and custody rules apply to a direct lookup and
        # to a whole-index pass. Only the latter walks the volume.
        if retired_lease is None:
            if mode is CollectMode.APPLY:
                _sweep_tombstones(index, root, delete or _default_delete)
            elif mode is CollectMode.ELIGIBILITY and not pending_tombstones:
                pending_tombstones = _has_pending_tombstones(index)
            valid, rejected = _scan_records(index)
            invalid.extend(rejected)
            targets = _unrecorded_targets(index, valid)
        else:
            from molt.checkout_state import CHECKOUT_STATE_CONTAINERS
            from molt.dx import checkout_component

            relative = PurePosixPath(
                *CHECKOUT_STATE_CONTAINERS["cargo-target"],
                checkout_component(retired_lease),
            )
            expected = ArtifactRecord(index, "cargo-target", relative, retired_lease)
            path = index.record_path(expected.key)
            current = _read_record(index, path)
            valid = (expected,) if current == expected else ()
            targets = []
            if current is None:
                if os.path.lexists(path):
                    invalid.append(path)
                elif _is_cargo_target(expected.path) and indexed_target(
                    expected.path
                ) == (expected.path, root):
                    targets.append(expected.path)
        records: list[tuple[ArtifactRecord, float, bool]] = []
        for target in targets:
            relative = _relative(index, target)
            lease = _adopted_lease(target)
            if relative is None or (
                retired_lease is not None and lease != retired_lease
            ):
                continue
            used = _observed_activity(target)
            adopted = ArtifactRecord(index, "cargo-target", relative, lease)
            if mode is CollectMode.APPLY:
                with _record_lock(index, adopted.key, shared=True, wait=True):
                    try:
                        _write_record(index, "cargo-target", relative, lease, used)
                    except _AlreadyRegistered:
                        # Another publisher won after inventory. Its ownership
                        # and activity belong to the next scan.
                        continue
            records.append((adopted, used, True))
        records.extend((entry, _last_activity(entry), False) for entry in valid)
        try:
            index_device = index.directory.stat().st_dev
        except OSError:
            index_device = index.anchor.stat().st_dev
        free = measure(index.anchor)
        free_before += free
        if (
            retired_lease is None
            and mode is CollectMode.APPLY
            and sum(
                _retire_dead_test_artifacts(record.path, delete or _default_delete)
                for record, *_ in records
            )
        ):
            free = measure(index.anchor)
        orphans: list[tuple[Decision, os.stat_result | None]] = []
        lru: list[tuple[Decision, os.stat_result | None]] = []
        for record, used, adopted_here in records:
            reason: RetireReason | KeepReason
            observed = None
            try:
                observed = record.path.lstat()
            except FileNotFoundError:
                reason = RetireReason.GHOST
            except OSError:
                reason = KeepReason.OTHER_DEVICE
            else:
                recent_use = moment - used < PROTECTION_WINDOW_S
                if observed.st_dev != index_device:
                    reason = KeepReason.OTHER_DEVICE
                elif record.lease is not None:
                    if recent_use and record.lease != retired_lease:
                        reason = KeepReason.RECENT_USE
                    elif _owner_gone(record.lease, root):
                        reason = RetireReason.OWNER_GONE
                    else:
                        reason = KeepReason.LIVE_LEASE
                elif not recent_use:
                    reason = RetireReason.LRU_SHORTFALL
                elif refusal_bytes is not None:
                    reason = RetireReason.REFUSAL_SHORTFALL
                else:
                    reason = KeepReason.RECENT_USE
            proposal = Decision(record, used, adopted_here, reason)
            if isinstance(reason, KeepReason):
                decisions.append(proposal)
            elif reason in (RetireReason.GHOST, RetireReason.OWNER_GONE):
                orphans.append((proposal, observed))
            else:
                lru.append((proposal, observed))
        for candidate, observed in orphans:
            decision, free = _retire(
                candidate, observed, mode, measure, free, protected, delete, roots
            )
            decisions.append(decision)
        lru.sort(key=lambda row: row[0].last_use)
        for candidate, observed in lru:
            recent = candidate.reason is RetireReason.REFUSAL_SHORTFALL
            needed = refusal_bytes if recent else required_free_bytes
            if stall is not None or needed is None or free >= needed:
                reason = KeepReason.RECENT_USE if recent else KeepReason.NOT_NEEDED
                decisions.append(replace(candidate, reason=reason))
                continue
            before = free
            decision, free = _retire(
                candidate, observed, mode, measure, free, protected, delete, roots
            )
            decisions.append(decision)
            if decision.retire is None and blocking is None:
                blocking = decision
            # A retirement that frees far less than its size (snapshots or
            # clone-shared blocks hold the space) would otherwise drain
            # every idle target for nothing: stop and report the numbers.
            if (
                decision.retire is not None
                and decision.size_bytes > 0
                and free - before < decision.size_bytes * _MIN_RETIREMENT_GAIN
            ):
                stall = {
                    "path": str(decision.record.path),
                    "bytes": decision.size_bytes,
                    "measured_gain": free - before,
                    "free": free,
                    "required": required_free_bytes,
                }
        if (
            required_free_bytes is not None
            and free < required_free_bytes
            and blocking is None
        ):
            blocking = next(
                (d for d in reversed(decisions) if d.keep is KeepReason.LIVE_LEASE),
                None,
            )
        free_after += free
    return CollectionReport(
        mode,
        tuple(decisions),
        free_before,
        free_after,
        blocking,
        tuple(invalid),
        stall,
        pending_tombstones,
    )


def _retire(
    candidate: Decision,
    observed: os.stat_result | None,
    mode: CollectMode,
    measure: Callable[[Path], int],
    free: int,
    protected: Callable[[Path, Path | None], bool] | None,
    delete: Deleter | None,
    roots: tuple[Path, ...],
) -> tuple[Decision, int]:
    """Decide and (in APPLY) retire one candidate under its exclusive lock."""
    delete = _default_delete if delete is None else delete
    record, target = candidate.record, candidate.record.path

    def keep(
        reason: KeepReason, size: int = 0, error: str | None = None
    ) -> tuple[Decision, int]:
        return replace(candidate, reason=reason, size_bytes=size, error=error), free

    def unchanged() -> bool:
        from molt.file_publication import metadata_is_link_like

        try:
            current = target.lstat()
        except FileNotFoundError:
            return observed is None
        except OSError:
            return False
        return (
            observed is not None
            and stat.S_ISDIR(current.st_mode)
            and not metadata_is_link_like(current)
            and os.path.samestat(current, observed)
        )

    exists = observed is not None
    if mode is not CollectMode.APPLY:
        # Read-only queries create no lock file and take no lock.
        if _lock_file_held(record.index.run_owner_lock_path(record.key)):
            return keep(KeepReason.RUN_OWNED)
        if _lock_file_held(record.index.lock_path(record.key)):
            return keep(KeepReason.RECORD_HELD)
        if not unchanged():
            return keep(KeepReason.PROTECTED)
        if record.lease is not None and not _owner_gone(
            record.lease, record.index.anchor
        ):
            return keep(KeepReason.LIVE_LEASE)
        if exists and target_lock_held(target, roots):
            return keep(KeepReason.BUILD_LOCK_HELD)
        if exists and protected is not None and protected(target, record.lease):
            return keep(KeepReason.PROTECTED)
        if mode is CollectMode.ELIGIBILITY:
            if not exists:
                return keep(KeepReason.NOT_NEEDED)
            from molt.file_deletion import owned_leaf

            try:
                owned_leaf(target, record.index.anchor)
            except (OSError, ValueError) as error:
                return keep(KeepReason.DELETE_FAILED, error=str(error))
            size = 0
        else:
            size = allocated_bytes(target) if exists else 0
        return replace(candidate, size_bytes=size), free + size
    with (
        _run_owner_lock(record.index, record.key) as owner,
        _record_lock(record.index, record.key, shared=False, wait=False) as handle,
    ):
        if owner is None:
            return keep(KeepReason.RUN_OWNED)
        if handle is None:
            return keep(KeepReason.RECORD_HELD)
        if _read_record(record.index, record.index.record_path(record.key)) != record:
            return keep(KeepReason.PROTECTED)
        if _last_activity(record) > candidate.last_use:
            return keep(KeepReason.RECENT_USE)
        if not unchanged():
            return keep(KeepReason.RECENT_USE)
        with ExitStack() as build_locks:
            # Hold every build lock the target and its build control carry
            # through the rename: a canonical launch waits on the record
            # lock, and a raw cargo that starts now waits on its own lock.
            if exists and not _hold_build_locks(build_locks, target, roots):
                return keep(KeepReason.BUILD_LOCK_HELD)
            if exists and protected is not None and protected(target, record.lease):
                return keep(KeepReason.PROTECTED)
            size = allocated_bytes(target) if exists else 0
            # The pathname can be leased again during discovery or sizing.
            if record.lease is not None and not _owner_gone(
                record.lease, record.index.anchor
            ):
                return keep(KeepReason.LIVE_LEASE)
            if exists:
                # Rename first: a crash mid-delete leaves a tombstone, never a
                # partial tree at the coordinate a later run would reuse. Check
                # custody before the move: the tombstone lies inside the root
                # even when a linked ancestor put the target outside it.
                tombstone = (
                    record.index.tombstones / f"{record.key}-{secrets.token_hex(4)}"
                )
                from molt.file_deletion import owned_leaf

                try:
                    owned_leaf(target, record.index.anchor)
                except (OSError, ValueError) as error:
                    return keep(KeepReason.DELETE_FAILED, size, str(error))
                try:
                    tombstone.parent.mkdir(parents=True, exist_ok=True)
                    if not unchanged():
                        return keep(KeepReason.PROTECTED, size)
                    os.rename(target, tombstone)
                except OSError as error:
                    return keep(KeepReason.DELETE_FAILED, size, str(error))
        # The coordinate is empty now: drop the record under the locks, so a
        # run that holds them next records afresh, never under a stale record.
        record.index.record_path(record.key).unlink(missing_ok=True)
    if exists:
        # Delete outside the locks: a waiting ``hold_run`` gets the coordinate
        # at once, not after the tree. A tombstone this cannot delete stays
        # for the next collection's sweep; nothing names it.
        ok, error = delete(tombstone, record.index.anchor, target)
        if not ok:
            return keep(KeepReason.DELETE_FAILED, size, error or "delete failed")
    return replace(candidate, size_bytes=size), measure(record.index.anchor)

"""Typed artifact records and their index (storage_authority.md, HF-1047).

Every Cargo target under an artifact root has one record in an index on the
target's own volume. The record holds identity only: kind, the path relative
to the index anchor, and the leasing checkout. Its file mtime is the last
use, which only producers move.

One lock per record, derived from the record key, serializes use against
retirement. Lock files are never removed: unlinking a held lock would let a
second holder lock a fresh inode.

Invariants:
  I1. Only this module reads or writes ``target/.molt-artifacts``.
  I2. The anchor depends only on the root's path.
  I3. A record is published once, exclusively, under its own lock. Every
      use holds that lock shared; retirement must take it exclusive.
  I4. Candidates come from records and Cargo's own marker files, never names.
  I5. Only producers move last use: each use touches it at start and end.
"""

from __future__ import annotations

import atexit
import hashlib
import os
import re
import stat
import threading
import time
from collections.abc import Generator, Iterable
from contextlib import ExitStack, contextmanager
from dataclasses import dataclass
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


def index_for(root: Path) -> ArtifactIndex | None:
    """The index of artifact root ``root``, kept inside that root (I2).

    The index lives on the volume of the artifacts it records, and only a
    collector that visits ``root`` reads it, so a test's or another root's
    records never enter a decision. A Git checkout has no index: a target
    inside a checkout belongs to that checkout.
    """
    try:
        resolved = root.resolve(strict=True)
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
    """
    resolved = Path(os.path.abspath(path))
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
            Path(os.path.abspath(target)).relative_to(index.anchor).as_posix()
        )
    except ValueError:
        return None


@contextmanager
def _record_lock(
    index: ArtifactIndex, key: ArtifactKey, *, shared: bool, wait: bool
) -> Generator[_FileLockHandle | None]:
    from molt.file_locks import (
        _acquire_file_lock,
        _release_file_lock,
        _try_acquire_file_lock,
        lock_wait_s,
    )

    lock = index.lock_path(key)
    lock.parent.mkdir(parents=True, exist_ok=True)
    if wait:
        handle: _FileLockHandle | None = _acquire_file_lock(
            lock,
            timeout_s=lock_wait_s(),
            timeout_message=f"artifact record lock {lock} stayed held",
            shared=shared,
        )
    else:
        handle = _try_acquire_file_lock(lock, shared=shared)
    try:
        yield handle
    finally:
        if handle is not None:
            _release_file_lock(handle)


def _write_record(
    index: ArtifactIndex,
    kind: ArtifactKind,
    relative: PurePosixPath,
    lease: Path | None,
    used_at: float,
) -> ArtifactRecord:
    """Publish once under a lock the caller holds; keep an existing record."""
    from molt.exact_json import write_exact

    record = ArtifactRecord(index, kind, relative, lease)
    path = index.record_path(record.key)
    if path.is_file():
        existing = _read_record(index, path)
        return record if existing is None else existing
    path.parent.mkdir(parents=True, exist_ok=True)
    try:
        write_exact(
            path,
            {
                "schema": INDEX_SCHEMA,
                "kind": kind,
                "path": relative.as_posix(),
                "lease": None if lease is None else str(lease),
            },
            exclusive=True,
        )
    except FileExistsError:
        existing = _read_record(index, path)
        return record if existing is None else existing
    os.utime(path, (used_at, used_at))
    return record


def record_artifact(
    target: Path,
    *,
    root: Path,
    lease: Path | None,
    used_at: float,
) -> ArtifactRecord | None:
    """The record of Cargo target ``target`` under ``root``, created if absent.

    Ensures: exactly one record exists for the target. A new record's last
    use is ``used_at``; an existing record is returned unchanged, its lease
    and last use included. None when ``root`` has no index or the target lies
    outside it. The write happens under the record's shared lock (I3).
    """
    index = index_for(root)
    if index is None:
        return None
    relative = _relative(index, target)
    if relative is None:
        return None
    key = artifact_key("cargo-target", relative)
    with _record_lock(index, key, shared=True, wait=True):
        return _write_record(index, "cargo-target", relative, lease, used_at)


def touch_artifact(target: Path, *, root: Path, at: float | None = None) -> None:
    """Mark ``target`` used: one ``utime`` on its record; no record, no write."""
    index = index_for(root)
    relative = None if index is None else _relative(index, target)
    if index is None or relative is None:
        return
    record = index.record_path(artifact_key("cargo-target", relative))
    try:
        os.utime(record, None if at is None else (at, at))
    except FileNotFoundError:
        return


@contextmanager
def artifact_use(paths: Iterable[Path]) -> Generator[tuple[_FileLockHandle, ...]]:
    """Hold shared use of each indexed Cargo target that ``paths`` name.

    ``molt.checkout_state.checkout_state_use`` enters this for every root a
    command, build or child process uses, so the collector's exclusive lock
    fails while the use lasts (I3). Use is touched at start and at end (I5).
    It yields the held handles, so an exec handoff transfers them with the
    use's other locks.
    """
    held: dict[tuple[Path, ArtifactKey], tuple[ArtifactIndex, Path, Path]] = {}
    for path in paths:
        located = indexed_target(path)
        if located is None:
            continue
        index = index_for(located[1])
        relative = None if index is None else _relative(index, located[0])
        if index is None or relative is None:
            continue
        held[(index.anchor, artifact_key("cargo-target", relative))] = (
            index,
            located[0],
            located[1],
        )
    with ExitStack() as stack:
        handles: list[_FileLockHandle] = []
        for (_, key), (index, target, root) in sorted(held.items()):
            handle = stack.enter_context(
                _record_lock(index, key, shared=True, wait=True)
            )
            if handle is not None:
                handles.append(handle)
            touch_artifact(target, root=root)
        try:
            yield tuple(handles)
        finally:
            for _, target, root in held.values():
                touch_artifact(target, root=root)


_HELD: dict[tuple[Path, ArtifactKey], tuple[_FileLockHandle, Path, Path]] = {}
_HELD_GUARD = threading.Lock()


def _touch_held() -> None:
    with _HELD_GUARD:
        held = list(_HELD.values())
    for _, target, root in held:
        try:
            touch_artifact(target, root=root)
        except OSError:
            continue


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
    from molt.file_locks import _acquire_file_lock, lock_wait_s

    located = indexed_target(cargo_target)
    if located is None:
        return
    target, root = located
    index = index_for(root)
    relative = None if index is None else _relative(index, target)
    if index is None or relative is None:
        return
    key = artifact_key("cargo-target", relative)
    with _HELD_GUARD:
        if (index.anchor, key) not in _HELD:
            lock = index.lock_path(key)
            lock.parent.mkdir(parents=True, exist_ok=True)
            handle = _acquire_file_lock(
                lock,
                timeout_s=lock_wait_s(),
                timeout_message=f"artifact record lock {lock} stayed held",
                shared=True,
            )
            if not _HELD:
                atexit.register(_touch_held)
            _HELD[(index.anchor, key)] = (handle, target, root)
            if lease is not None:
                _write_record(index, "cargo-target", relative, lease, time.time())
    touch_artifact(target, root=root)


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
        or PurePosixPath(relative).is_absolute()
        or ".." in PurePosixPath(relative).parts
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
    try:
        entries = sorted((index.directory / "records").glob("*.json"))
    except OSError:
        return ()
    records = (_read_record(index, path) for path in entries)
    return tuple(record for record in records if record is not None)


def _last_use(record: ArtifactRecord) -> float:
    try:
        return record.index.record_path(record.key).stat().st_mtime
    except OSError:
        return 0.0


def _is_cargo_target(path: Path) -> bool:
    return not path.is_symlink() and any(
        (path / marker).is_file() for marker in CARGO_TARGET_MARKERS
    )


def _unrecorded_targets(root: Path, index: ArtifactIndex) -> list[Path]:
    known = {record.path for record in read_records(index)}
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
        )
    return found


def cargo_targets(root: Path) -> tuple[Path, ...]:
    """Every present Cargo target of artifact root ``root``: recorded ones and
    the ones adoption would record (I6). Readers that work inside targets
    (toolchain partitions, quarantine, superseded layouts) enumerate here."""
    index = index_for(root)
    if index is None:
        return ()
    recorded = [record.path for record in read_records(index) if record.path.is_dir()]
    return tuple(dict.fromkeys((*recorded, *_unrecorded_targets(root, index))))


def is_cargo_target(path: Path, root: Path) -> bool:
    """Whether ``path`` is one of ``root``'s Cargo targets (not a session)."""
    return indexed_target(path) == (Path(os.path.abspath(path)), root) and (
        _is_cargo_target(path)
        or (
            (index := index_for(root)) is not None
            and (relative := _relative(index, path)) is not None
            and index.record_path(artifact_key("cargo-target", relative)).is_file()
        )
    )

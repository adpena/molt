#!/usr/bin/env python3
from __future__ import annotations

from molt.typed_cache import typed_cache

import argparse
import heapq
import json
import os
import re
import shutil
import stat
import sys
import time
from collections import Counter
from collections.abc import Mapping
from contextlib import ExitStack, contextmanager
from collections.abc import Callable, Generator
from dataclasses import dataclass, field, replace
from pathlib import Path
from typing import TYPE_CHECKING, Any, Literal, TypedDict

from molt.default_paths import (
    BUILD_ARTIFACTS_CACHE_DIRECTORY,
    FRONTEND_RECORD_FILES_DIRECTORY,
    FRONTEND_RECORD_FILES_LAYOUT,
    FRONTEND_RECORD_INDEX_SUFFIX,
    FRONTEND_RECORD_PACK_INDEX_SUFFIX,
    frontend_record_files_root,
    SYNTAX_FACTS_DIRECTORY,
    syntax_facts_store_root,
    RETIRED_CACHE_LOCK_NAMES,
    RETIRED_LOCK_MIN_IDLE_S,
    hot_state,
    build_artifacts_entry,
    CACHE_MAINTENANCE_INTERVAL_SECONDS as AUTOMATIC_PRUNE_INTERVAL_SECONDS,
    NATIVE_STDLIB_ARCHIVE_CACHE_DIRECTORY,
    NATIVE_STDLIB_OBJECT_CACHE_DIRECTORY,
    SHARED_STDLIB_CACHE_DIRECTORY,
    SHARED_SOURCE_RECORDS_DIRECTORY,
    WASM_LINK_CACHE_DIRECTORY,
    WASM_LINK_CACHE_FAMILIES,
    TOOLCHAIN_SYMBOL_FACTS_CACHE_DIRECTORY,
    RUNTIME_WASM_CACHE_DIRECTORY,
    RUNTIME_WASM_CACHE_RETIREMENT_SCOPE,
    _default_molt_cache,
    protected_cache_roots,
    shared_cache_lock_path,
    is_backend_cache_artifact_name,
    backend_cache_sync_receipt_path,
    backend_cache_artifact_for_sync_receipt,
    backend_cache_publication_lock_name,
    native_stdlib_archive_cache_entry,
    native_stdlib_object_cache_entry,
    resolve_budget,
    shared_stdlib_cache_entry,
    toolchain_symbol_facts_cache_entry,
    runtime_wasm_cache_entry,
    wasm_link_cache_paths,
)

from molt.file_publication import (
    durable_remove_path,
    is_staged_file_path,
    metadata_is_link_like,
    reclaim_retired_paths,
    resolve_owned_path,
    unlink_owned_file,
)

from molt.file_locks import (
    _acquire_file_lock,
    _file_lock_owned_operation,
    _release_file_lock,
    _try_acquire_file_lock,
)


if TYPE_CHECKING:
    from molt.cli.source_record_store import SourceRecordMetadata


def _enter_background_disk_priority() -> Callable[[], None] | None:
    """Throttle this thread's disk I/O; return the restoring call, or None.

    macOS ``setiopolicy_np(IOPOL_TYPE_DISK, IOPOL_SCOPE_THREAD,
    IOPOL_THROTTLE)``, Linux ``ioprio_set`` to the idle class, Windows
    ``THREAD_MODE_BACKGROUND_BEGIN``. Advisory: any failure keeps the normal
    priority.
    """
    import ctypes
    import platform

    try:
        if sys.platform == "darwin":
            libc = ctypes.CDLL(None, use_errno=True)
            previous = libc.getiopolicy_np(0, 1)
            if previous < 0 or libc.setiopolicy_np(0, 1, 3) != 0:
                return None
            return lambda: libc.setiopolicy_np(0, 1, previous)
        if sys.platform.startswith("linux"):
            numbers = {"x86_64": (251, 252), "aarch64": (30, 31)}
            machine = platform.machine()
            if machine not in numbers:
                return None
            set_number, get_number = numbers[machine]
            libc = ctypes.CDLL(None, use_errno=True)
            previous = libc.syscall(get_number, 1, 0)
            if previous < 0 or libc.syscall(set_number, 1, 0, 3 << 13) != 0:
                return None
            return lambda: libc.syscall(set_number, 1, 0, previous)
        if sys.platform == "win32":
            kernel32 = ctypes.WinDLL("kernel32")
            thread = kernel32.GetCurrentThread()
            if not kernel32.SetThreadPriority(thread, 0x00010000):
                return None
            return lambda: kernel32.SetThreadPriority(thread, 0x00020000)
    except (OSError, AttributeError):
        return None
    return None


@contextmanager
def _background_disk_priority() -> Generator[None]:
    """Run a cache sweep at background disk priority, so its many unlinks and
    stats never compete with a build for the device."""
    restore = _enter_background_disk_priority()
    try:
        yield
    finally:
        if restore is not None:
            restore()


def _hot_volume_free(root: Path) -> int:
    """Free bytes on the hot-state root's volume."""
    return shutil.disk_usage(root).free


_HEX2 = re.compile(r"[0-9a-f]{2}")
_HEX64 = re.compile(r"[0-9a-f]{64}")
_PY3_MINOR = re.compile(r"py3[0-9]{2}")
# A syntax facts record: its text key, then whether it names a package and
# the digest of its package and native support selection.
_SYNTAX_FACTS_RECORD = re.compile(r"[0-9a-f]{64}\.[np][0-9a-f]{16}")
_BACKEND_IDLE_SECONDS = 5 * 24 * 60 * 60


@dataclass(frozen=True)
class _BackendCacheLayout:
    directory: str
    tag: bytes
    artifact_magic: bytes
    max_entries: int
    disk_mib: int


@typed_cache(maxsize=1)
def _backend_cache_layout() -> _BackendCacheLayout:
    layout = json.loads(
        Path(__file__).with_name("backend_cache_layout.json").read_bytes()
    )
    return _BackendCacheLayout(
        layout["directory"],
        layout["tag"].encode("ascii"),
        layout["artifact_magic"].encode("ascii"),
        layout["max_entries"],
        layout["disk_mib"],
    )


def _backend_capacity(environ: Mapping[str, str]) -> tuple[int, int]:
    layout = _backend_cache_layout()

    def limit(name: str, default: int, maximum: int) -> int:
        value = environ.get(name, "")
        if len(value) > 21 or re.fullmatch(r"\+?[0-9]+", value) is None:
            return default
        parsed = int(value)
        return parsed if parsed <= maximum else default

    entries = limit(
        "MOLT_BACKEND_TIR_CACHE_MAX_ENTRIES", layout.max_entries, 2 * sys.maxsize + 1
    )
    mib = limit("MOLT_BACKEND_TIR_CACHE_DISK_MB", layout.disk_mib, (1 << 44) - 1)
    return entries, mib * 1024 * 1024


@dataclass(frozen=True)
class _BackendNamespace:
    directories: tuple[tuple[Path, os.stat_result], ...]
    tag: Path
    tag_stat: os.stat_result
    lock: Path
    lock_stat: os.stat_result

    def unchanged(self) -> bool:
        try:
            return (
                all(
                    os.path.samestat(path.lstat(), observed)
                    for path, observed in self.directories
                )
                and os.path.samestat(self.lock.lstat(), self.lock_stat)
                and _same_cache_generation(self.tag.lstat(), self.tag_stat)
            )
        except OSError:
            return False


def _default_cache_root() -> Path:
    return _default_molt_cache()


@dataclass
class CacheEntry:
    path: Path
    size_bytes: int
    metadata: os.stat_result
    lock_path: Path | None = None
    retirement_scope: str | None = None
    companions: tuple[tuple[Path, os.stat_result], ...] = ()
    absent_peer: Path | None = None
    minimum_idle_seconds: float = 0.0
    backend_namespace: _BackendNamespace | None = None

    @property
    def mtime(self) -> float:
        return self.metadata.st_mtime


class PruneCompleted(TypedDict):
    status: Literal["completed"]
    cache_root: str
    entries_before: int
    inventory_elapsed_seconds: float
    elapsed_seconds: float
    entries_removed: int
    entries_remaining: int
    entries_busy: int
    entries_failed: int
    bytes_before: int
    bytes_remaining: int
    bytes_removed: int
    bytes_removed_human: str
    bytes_basis: Literal["file-bytes-plus-source-record-payload-bytes"]
    source_records_before: int
    source_records_removed: int
    source_record_payload_bytes_before: int
    source_record_payload_bytes_removed: int
    source_record_physical_before: dict[str, int | None] | None
    source_record_physical_after: dict[str, int | None] | None
    source_record_maintenance_failed: bool
    source_record_maintenance_busy: bool
    source_record_store_unmigrated: bool
    source_record_checkpoint_busy: bool | None
    protected_state: list[str]
    legacy_native_state: list[str]
    legacy_source_record_state: list[str]
    # Unheld files of the per-key lock families the stripes replaced (HF-942).
    retired_lock_files_removed: int


class PruneSkipped(TypedDict):
    status: Literal["busy", "recent"]
    cache_root: str


def _format_bytes(size: int) -> str:
    units = ["B", "KiB", "MiB", "GiB", "TiB"]
    value = float(size)
    for unit in units:
        if value < 1024.0 or unit == units[-1]:
            return f"{value:.1f}{unit}"
        value /= 1024.0
    return f"{size}B"


def _entry_size_bytes(path: Path) -> int:
    if path.is_symlink():
        return 0
    if path.is_file():
        try:
            return path.stat().st_size
        except OSError:
            return 0
    total = 0
    for child in path.rglob("*"):
        if child.is_symlink() or not child.is_file():
            continue
        try:
            total += child.stat().st_size
        except OSError:
            continue
    return total


def _children(path: Path) -> list[Path]:
    # Two cleanup consumers may legitimately remove the same entry between
    # discovery steps. Other I/O failures remain operational failures.
    try:
        return list(path.iterdir())
    except FileNotFoundError:
        return []


def _is_direct_directory(path: Path) -> bool:
    try:
        return stat.S_ISDIR(path.lstat().st_mode)
    except FileNotFoundError:
        return False


def _legacy_native_entry(path: Path) -> bool:
    # Pre-e9b0b9be8 writers may keep required outputs and compilation scratch
    # here; the final publication lock does not cover their whole lifetime.
    # Current standalone publishers still create *.publish.lock. Keep that
    # inode/name even when unheld: an already-open waiter may acquire it later.
    # Age or one successful lock attempt cannot retire this shared protocol.
    # HF-282 requires a versioned namespace or an explicitly quiescent purge.
    name = path.name
    return (
        name.startswith(("stdlib_shared_", ".stdlib_shared_"))
        or name == "native-stdlib-objects"
        or name.endswith(".publish.lock")
        or name.endswith(".objects.tmp")
    )


@dataclass(slots=True)
class _LegacyStandaloneNames:
    """Ephemeral dot-component index of adjacent legacy publication owners."""

    children: dict[str, _LegacyStandaloneNames] = field(default_factory=dict)
    terminal: bool = False

    def add(self, stem: str) -> None:
        node = self
        for component in stem.split("."):
            child = node.children.get(component)
            if child is None:
                child = _LegacyStandaloneNames()
                node.children[component] = child
            node = child
        node.terminal = True

    def _matches(self, components: list[str], *, exact: bool) -> bool:
        node = self
        for component in components:
            if node.terminal:
                return True
            child = node.children.get(component)
            if child is None:
                return False
            node = child
        return exact and node.terminal

    def protects(self, name: str) -> bool:
        if not self.children:
            return False
        components = name.split(".")
        return self._matches(components, exact=True) or (
            name.startswith(".") and self._matches(components[1:], exact=False)
        )


def _read_backend_prefix(path: Path, observed: os.stat_result, size: int) -> bytes:
    from molt.file_hashing import open_stable_read_descriptor

    with os.fdopen(open_stable_read_descriptor(path), "rb", buffering=0) as stream:
        if not _same_cache_generation(observed, os.fstat(stream.fileno())):
            return b""
        return stream.read(size)


def _backend_cache_entries(layout_root: Path) -> Generator[CacheEntry]:
    """Admit immutable envelope leaves from positively owned namespaces."""
    layout = _backend_cache_layout()
    try:
        root_stat = layout_root.lstat()
    except FileNotFoundError:
        return
    if not stat.S_ISDIR(root_stat.st_mode) or metadata_is_link_like(root_stat):
        return
    for namespace in _children(layout_root):
        if not _HEX64.fullmatch(namespace.name):
            continue
        functions = namespace / "functions"
        tag, lock = namespace / "CACHEDIR.TAG", namespace / ".trim.lock"
        try:
            namespace_stat = namespace.lstat()
            if not stat.S_ISDIR(namespace_stat.st_mode) or metadata_is_link_like(
                namespace_stat
            ):
                continue
            functions_stat = functions.lstat()
            if not stat.S_ISDIR(functions_stat.st_mode) or metadata_is_link_like(
                functions_stat
            ):
                continue
            directories = (
                (layout_root, root_stat),
                (namespace, namespace_stat),
                (functions, functions_stat),
            )
            tag_stat, lock_stat = tag.lstat(), lock.lstat()
            if (
                not stat.S_ISREG(tag_stat.st_mode)
                or metadata_is_link_like(tag_stat)
                or tag_stat.st_size != len(layout.tag)
                or not stat.S_ISREG(lock_stat.st_mode)
                or metadata_is_link_like(lock_stat)
                or _read_backend_prefix(tag, tag_stat, len(layout.tag)) != layout.tag
            ):
                continue
            owner = _BackendNamespace(directories, tag, tag_stat, lock, lock_stat)
            for leaf in _children(functions):
                if leaf.suffix != ".bin" or not _HEX64.fullmatch(leaf.stem):
                    continue
                try:
                    observed = leaf.lstat()
                    if not stat.S_ISREG(observed.st_mode) or metadata_is_link_like(
                        observed
                    ):
                        continue
                    # Versioned artifact envelope: magic, artifact kind (0),
                    # lowercase SHA-256 key, big-endian length, SHA-256, bytes.
                    # Full payload authentication belongs to the compiler read.
                    prefix = layout.artifact_magic + b"\x00" + leaf.stem.encode("ascii")
                    header = _read_backend_prefix(leaf, observed, len(prefix) + 8)
                    payload_size = observed.st_size - len(prefix) - 8 - 32
                    if payload_size <= 0 or header != prefix + payload_size.to_bytes(
                        8, "big"
                    ):
                        continue
                    yield CacheEntry(
                        leaf,
                        observed.st_size,
                        observed,
                        lock,
                        absent_peer=leaf.with_suffix(".poison"),
                        backend_namespace=owner,
                    )
                except OSError:
                    continue
        except OSError:
            continue


def _shared_stdlib_generations(cache_root: Path) -> Generator[CacheEntry]:
    """Read the flat archive-generation records without entering payloads."""
    from molt.cli.generation_store import GENERATION_STORE_IDLE_SECONDS

    namespace = cache_root / SHARED_STDLIB_CACHE_DIRECTORY
    try:
        owner = namespace.lstat()
    except FileNotFoundError:
        return
    if (
        not stat.S_ISDIR(owner.st_mode)
        or metadata_is_link_like(owner)
        or owner.st_dev != cache_root.stat().st_dev
    ):
        return
    for root in _children(namespace):
        try:
            root, lock = shared_stdlib_cache_entry(cache_root, root.name)
            metadata = root.lstat()
        except (FileNotFoundError, ValueError):
            continue
        if (
            stat.S_ISDIR(metadata.st_mode)
            and not metadata_is_link_like(metadata)
            and metadata.st_dev == owner.st_dev
        ):
            # Publication creates the canonical digest directory; readers
            # refresh its time without mutating immutable archive bytes.
            yield CacheEntry(
                root,
                0,
                metadata,
                lock,
                minimum_idle_seconds=GENERATION_STORE_IDLE_SECONDS,
            )


def _collect_entries(
    cache_root: Path,
    *,
    environ: Mapping[str, str] | None = None,
    sized: bool = True,
) -> list[CacheEntry]:
    """Every evictable entry. ``sized=False`` skips the payload walks: a
    shortfall reclaim measures free space instead of summing entry bytes."""
    cache_root = cache_root.resolve(strict=False)
    entries: list[CacheEntry] = []
    protected = protected_cache_roots(cache_root, environ=environ)
    if cache_root in protected:
        return entries

    def append(
        path: Path,
        lock: Path | None = None,
        *,
        retirement_scope: str | None = None,
        companions: tuple[Path, ...] = (),
        absent_peer: Path | None = None,
        minimum_idle_seconds: float = 0.0,
    ) -> None:
        try:
            metadata = path.lstat()
        except FileNotFoundError:
            return
        observed_companions = []
        for companion in companions:
            try:
                companion_metadata = companion.lstat()
            except FileNotFoundError:
                continue
            if not stat.S_ISREG(companion_metadata.st_mode):
                return
            observed_companions.append((companion, companion_metadata))
        entries.append(
            CacheEntry(
                path,
                (_entry_size_bytes(path) if sized else 0)
                + sum(row.st_size for _, row in observed_companions),
                metadata,
                lock,
                retirement_scope,
                tuple(observed_companions),
                absent_peer,
                minimum_idle_seconds,
            )
        )

    children = _children(cache_root)
    standalone_names = _LegacyStandaloneNames()
    for child in children:
        if child.name.endswith(".publish.lock"):
            standalone_names.add(Path(child.name.removesuffix(".publish.lock")).stem)
    for child in children:
        if (
            child.absolute() in protected
            or is_staged_file_path(child)
            or _legacy_native_entry(child)
            or standalone_names.protects(child.name)
        ):
            continue
        if child.name == _backend_cache_layout().directory:
            entries.extend(_backend_cache_entries(child))
            continue
        if child.name in {
            "module_analysis",
            "module_lowering",
        } and _is_direct_directory(child):
            # Retired file tiers remain cleanup-only namespaces. Older processes
            # admit immutable leaves and tolerate a miss; stages remain owned.
            for leaf in _children(child):
                if leaf.suffix == ".json" and leaf.is_file() and not leaf.is_symlink():
                    append(leaf)
            continue
        if child.name == RUNTIME_WASM_CACHE_DIRECTORY and _is_direct_directory(child):
            from molt.cli.generation_store import GENERATION_STORE_IDLE_SECONDS

            for family in _children(child):
                if not _is_direct_directory(family):
                    continue
                try:
                    _root, lock = runtime_wasm_cache_entry(cache_root, family.name)
                except ValueError:
                    continue
                append(
                    family,
                    lock,
                    retirement_scope=RUNTIME_WASM_CACHE_RETIREMENT_SCOPE,
                    minimum_idle_seconds=GENERATION_STORE_IDLE_SECONDS,
                )
            continue
        if (
            child.name == TOOLCHAIN_SYMBOL_FACTS_CACHE_DIRECTORY
            and _is_direct_directory(child)
        ):
            # Completed facts are eagerly decoded into reader custody. A miss
            # recomputes them; stages, future schemas and unknown names have no
            # eviction authority here.
            for schema_root in _children(child):
                if not _is_direct_directory(schema_root):
                    continue
                try:
                    version = int(schema_root.name.removeprefix("v"))
                    canonical_schema = toolchain_symbol_facts_cache_entry(
                        cache_root, version, "0" * 64
                    ).parent
                except ValueError:
                    continue
                if canonical_schema != schema_root:
                    continue
                for leaf in _children(schema_root):
                    try:
                        expected = toolchain_symbol_facts_cache_entry(
                            cache_root, version, leaf.stem
                        )
                    except ValueError:
                        continue
                    if expected == leaf and leaf.is_file() and not leaf.is_symlink():
                        append(leaf)
            continue
        if child.name == SHARED_STDLIB_CACHE_DIRECTORY:
            entries.extend(
                replace(entry, size_bytes=_entry_size_bytes(entry.path))
                if sized
                else entry
                for entry in _shared_stdlib_generations(cache_root)
            )
            continue
        if child.name in {
            NATIVE_STDLIB_ARCHIVE_CACHE_DIRECTORY,
            NATIVE_STDLIB_OBJECT_CACHE_DIRECTORY,
        } and _is_direct_directory(child):
            for entry_root in _children(child):
                if (
                    child.name == NATIVE_STDLIB_OBJECT_CACHE_DIRECTORY
                    and len(entry_root.name) == 2
                    and all(c in "0123456789abcdef" for c in entry_root.name)
                ):
                    # Previous producers used flat files plus adjacent locks in
                    # a two-hex shard. They do not share current entry stripes.
                    continue
                try:
                    if child.name == NATIVE_STDLIB_ARCHIVE_CACHE_DIRECTORY:
                        _root, lock = native_stdlib_archive_cache_entry(
                            cache_root, entry_root.name
                        )
                    else:
                        _root, lock = native_stdlib_object_cache_entry(
                            cache_root, entry_root.name
                        )
                except ValueError:
                    # No immutable-entry protocol owns unknown names.
                    continue
                append(entry_root, lock)
            continue
        if child.name == BUILD_ARTIFACTS_CACHE_DIRECTORY and _is_direct_directory(
            child
        ):
            # One build configuration's intermediates per root, evicted under
            # the lock its build holds (build_output_layout._claim_artifacts_root).
            # The lock files beside the roots are not entries.
            for entry_root in _children(child):
                if not _is_direct_directory(entry_root):
                    continue
                try:
                    _root, lock = build_artifacts_entry(cache_root, entry_root.name)
                except ValueError:
                    continue
                append(entry_root, lock)
            continue
        if child.name == WASM_LINK_CACHE_DIRECTORY and _is_direct_directory(child):
            for family_root in _children(child):
                if (
                    family_root.name not in WASM_LINK_CACHE_FAMILIES
                    or not _is_direct_directory(family_root)
                ):
                    continue
                for schema_root in _children(family_root):
                    if schema_root.name == ".locks":
                        continue
                    try:
                        wasm_link_cache_paths(
                            child, family_root.name, schema_root.name, "0" * 64
                        )
                    except ValueError:
                        continue
                    if not _is_direct_directory(schema_root):
                        continue
                    for entry_root in _children(schema_root):
                        try:
                            _root, lock = wasm_link_cache_paths(
                                child,
                                family_root.name,
                                schema_root.name,
                                entry_root.name,
                            )
                        except ValueError:
                            continue
                        append(entry_root, lock)
            continue
        if child.name == FRONTEND_RECORD_FILES_DIRECTORY:
            continue  # Collected below at their resolved root.
        if child.name == SHARED_SOURCE_RECORDS_DIRECTORY and _is_direct_directory(
            child
        ):
            # A namespace is one SQLite/WAL identity. Only older namespaces
            # speaking the lifetime protocol can retire, under their exclusive
            # reader lock; current/newer and legacy flat stores stay untouched.
            from molt.cli.source_record_store import (
                SOURCE_RECORD_RETIREMENT_SCOPE,
                source_record_namespace_paths,
                superseded_store_namespace,
            )

            for namespace in _children(child):
                if superseded_store_namespace(namespace.name) and _is_direct_directory(
                    namespace
                ):
                    _, lock = source_record_namespace_paths(cache_root, namespace.name)
                    append(
                        namespace, lock, retirement_scope=SOURCE_RECORD_RETIREMENT_SCOPE
                    )
            continue
        if (
            is_backend_cache_artifact_name(child.name)
            and child.is_file()
            and not child.is_symlink()
        ):
            append(
                child,
                shared_cache_lock_path(
                    cache_root, backend_cache_publication_lock_name(child)
                ),
                companions=(backend_cache_sync_receipt_path(child),),
            )
        elif (artifact := backend_cache_artifact_for_sync_receipt(child)) is not None:
            if not artifact.exists() and child.is_file() and not child.is_symlink():
                append(
                    child,
                    shared_cache_lock_path(
                        cache_root, backend_cache_publication_lock_name(artifact)
                    ),
                    absent_peer=artifact,
                )
        # Unknown namespaces may own live mutable stages or persistent controls.
        # Their root is never an inferred recursive eviction unit.
    # Immutable record blobs and index files, at their resolved root (the
    # hot-state root when bound) and in the cache's own former layout: a
    # reader that loses one misses and recomputes, so each file is its own
    # entry and needs no lock. Future layouts and stages have no authority.
    for layout in sorted(
        {
            frontend_record_files_root(cache_root),
            cache_root / FRONTEND_RECORD_FILES_DIRECTORY / FRONTEND_RECORD_FILES_LAYOUT,
        }
    ):
        blobs, index = layout / "blobs", layout / "index"
        if _is_direct_directory(blobs):
            for shard in _children(blobs):
                if not (_is_direct_directory(shard) and _HEX2.fullmatch(shard.name)):
                    continue
                for leaf in _children(shard):
                    if (
                        _HEX64.fullmatch(leaf.name)
                        and leaf.name.startswith(shard.name)
                        and leaf.is_file()
                        and not leaf.is_symlink()
                    ):
                        append(leaf)
        if _is_direct_directory(index):
            for leaf in _children(index):
                if (
                    leaf.suffix
                    in (
                        FRONTEND_RECORD_INDEX_SUFFIX,
                        FRONTEND_RECORD_PACK_INDEX_SUFFIX,
                    )
                    and _HEX64.fullmatch(leaf.stem)
                    and leaf.is_file()
                    and not leaf.is_symlink()
                ):
                    append(leaf)
    # Module syntax facts (HF-938 R2, Q1): immutable records the Rust producer
    # writes, one file per producer digest, target minor, source text, package
    # and support selection. A reader that loses one recomputes it, so each
    # file is its own entry.
    for store in sorted(
        {syntax_facts_store_root(cache_root), cache_root / SYNTAX_FACTS_DIRECTORY}
    ):
        if not _is_direct_directory(store):
            continue
        # A source may have independent immutable location and normalized
        # result segments. Ignore stages, symlinks and unrecognized layouts.
        projections = store / "source-projections"
        if _is_direct_directory(projections):
            for shard in _children(projections):
                if not (_is_direct_directory(shard) and _HEX2.fullmatch(shard.name)):
                    continue
                for source in _children(shard):
                    if not (
                        _is_direct_directory(source)
                        and _HEX64.fullmatch(source.name)
                        and source.name.startswith(shard.name)
                    ):
                        continue
                    for shape in _children(source):
                        if not (
                            _is_direct_directory(shape)
                            and (
                                shape.name in {"locations", "physical"}
                                or _HEX64.fullmatch(shape.name)
                            )
                        ):
                            continue
                        for segment in _children(shape):
                            if (
                                _HEX64.fullmatch(segment.name)
                                and segment.is_file()
                                and not segment.is_symlink()
                            ):
                                append(segment)
        for producer in _children(store):
            if not (_is_direct_directory(producer) and _HEX64.fullmatch(producer.name)):
                continue
            for minor in _children(producer):
                if not (
                    _is_direct_directory(minor) and _PY3_MINOR.fullmatch(minor.name)
                ):
                    continue
                for shard in _children(minor):
                    if not (
                        _is_direct_directory(shard) and _HEX2.fullmatch(shard.name)
                    ):
                        continue
                    for leaf in _children(shard):
                        if (
                            leaf.suffix == ".json"
                            and _SYNTAX_FACTS_RECORD.fullmatch(leaf.stem)
                            and leaf.stem.startswith(shard.name)
                            and leaf.is_file()
                            and not leaf.is_symlink()
                        ):
                            append(leaf)
    return entries


def _same_cache_generation(left: os.stat_result, right: os.stat_result) -> bool:
    # CPython's Windows pathname stat exposes creation time as legacy ctime,
    # while fstat may expose ChangeTime. Compare the native creation field
    # explicitly; a pathname/descriptor pair must describe the same clock.
    if os.name == "nt":
        same_generation_time = left.st_birthtime_ns == right.st_birthtime_ns
    else:
        same_generation_time = left.st_ctime_ns == right.st_ctime_ns
    return (
        os.path.samestat(left, right)
        and left.st_size == right.st_size
        and left.st_mtime_ns == right.st_mtime_ns
        and same_generation_time
    )


@typed_cache(maxsize=1)
def _windows_timestamp_api() -> tuple[Any, Any, Any]:
    if os.name != "nt":
        raise OSError("Windows timestamp API is unavailable on this platform")
    import ctypes
    from ctypes import wintypes

    kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel32.CreateFileW.restype = wintypes.HANDLE
    kernel32.CreateFileW.argtypes = [
        wintypes.LPCWSTR,
        wintypes.DWORD,
        wintypes.DWORD,
        ctypes.c_void_p,
        wintypes.DWORD,
        wintypes.DWORD,
        wintypes.HANDLE,
    ]
    kernel32.SetFileTime.restype = wintypes.BOOL
    kernel32.SetFileTime.argtypes = [
        wintypes.HANDLE,
        ctypes.c_void_p,
        ctypes.c_void_p,
        ctypes.POINTER(wintypes.FILETIME),
    ]
    kernel32.CloseHandle.restype = wintypes.BOOL
    kernel32.CloseHandle.argtypes = [wintypes.HANDLE]
    return ctypes, kernel32, wintypes.FILETIME


def _refresh_cache_entry_mtime(path: Path, observed: os.stat_result, now: int) -> None:
    """Update the admitted generation through a pinned, no-follow descriptor.

    CPython 3.12's Windows utime supports neither descriptors nor no-follow
    paths. SetFileTime supplies the same operation on a no-follow Win32 handle;
    read-only sharing prevents replacement while its identity is qualified.
    POSIX uses futimens via os.utime. Neither path changes a replacement file.
    """
    if os.name == "nt":
        import msvcrt

        ctypes, kernel32, filetime = _windows_timestamp_api()
        spelling = os.fspath(path)
        if "\0" in spelling:
            raise ValueError("embedded null character")
        handle = kernel32.CreateFileW(
            spelling,
            0x0080 | 0x0100,  # FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES
            0x00000001,  # FILE_SHARE_READ; pin against writes and deletion.
            None,
            3,  # OPEN_EXISTING
            0x02000000 | 0x00200000,  # BACKUP_SEMANTICS | OPEN_REPARSE_POINT
            None,
        )
        if handle in (None, ctypes.c_void_p(-1).value):
            raise ctypes.WinError(ctypes.get_last_error())
        try:
            descriptor = msvcrt.open_osfhandle(handle, os.O_RDONLY | os.O_NOINHERIT)
        except BaseException:
            kernel32.CloseHandle(handle)
            raise
    else:
        descriptor = os.open(
            path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_CLOEXEC
        )
    try:
        metadata = os.fstat(descriptor)
        if (
            not (stat.S_ISREG(metadata.st_mode) or stat.S_ISDIR(metadata.st_mode))
            or getattr(metadata, "st_file_attributes", 0)
            & getattr(stat, "FILE_ATTRIBUTE_REPARSE_POINT", 0)
            or not _same_cache_generation(metadata, observed)
        ):
            return
        if os.name == "nt":
            ticks = now // 100 + 116444736000000000
            written = filetime(ticks & 0xFFFFFFFF, ticks >> 32)
            if not kernel32.SetFileTime(handle, None, None, ctypes.byref(written)):
                raise ctypes.WinError(ctypes.get_last_error())
        else:
            os.utime(descriptor, ns=(metadata.st_atime_ns, now))
    finally:
        os.close(descriptor)


def refresh_cache_entry_recency(
    path: Path,
    *,
    cache_root: Path | None = None,
    observed: os.stat_result | None = None,
) -> None:
    """Record admitted reuse on its optional eviction owner, never owned output.

    Directory entries already hold their canonical publication stripe. Lockless
    JSON/flat-file readers pass their cache root and the observation preceding
    admission; the existing prune lock serializes their metadata-only update.
    Recency is advisory: ordinary optional-cache I/O failure cannot fail a build.
    """
    handle = None
    try:
        metadata = observed if observed is not None else path.lstat()
        if not (stat.S_ISREG(metadata.st_mode) or stat.S_ISDIR(metadata.st_mode)):
            return
        now = time.time_ns()
        if now - metadata.st_mtime_ns < int(AUTOMATIC_PRUNE_INTERVAL_SECONDS * 1e9):
            return
        if cache_root is not None:
            if observed is None:
                return
            absolute = path.absolute()
            resolved = path.resolve(strict=False)
            if any(
                absolute.is_relative_to(root) or resolved.is_relative_to(root)
                for root in protected_cache_roots(cache_root)
            ):
                return
            lock_path = shared_cache_lock_path(cache_root, "prune")
            handle = _try_acquire_file_lock(lock_path)
            if handle is None:
                return
            with _file_lock_owned_operation(handle, expected_lock_path=lock_path):
                _refresh_cache_entry_mtime(path, observed, now)
        else:
            _refresh_cache_entry_mtime(path, metadata, now)
    except OSError:
        # The value has already been admitted and copied into reader custody.
        pass
    finally:
        if handle is not None:
            _release_file_lock(handle)


def _remove_entry(
    entry: CacheEntry, dry_run: bool, *, retirement_prepared: bool = False
) -> str:
    lock_handle = None
    try:
        namespace = entry.backend_namespace
        if namespace is not None and not namespace.unchanged():
            return "busy"
        if entry.lock_path is not None:
            try:
                lock_handle = _try_acquire_file_lock(
                    entry.lock_path, create=not dry_run and namespace is None
                )
            except FileNotFoundError:
                if namespace is not None:
                    return "busy"
                if not dry_run:
                    raise
                # No lock existed at observation time. A dry-run forecasts
                # eviction; it grants no capability for a later deletion.
            else:
                if lock_handle is None:
                    return "busy"
        if namespace is not None and not namespace.unchanged():
            return "busy"
        try:
            current = entry.path.lstat()
        except FileNotFoundError:
            return "busy" if namespace is not None else "removed"
        if not _same_cache_generation(current, entry.metadata):
            # A reader refreshed this entry (or a publisher replaced it) after
            # inventory. The old observation no longer owns its eviction.
            return "busy"
        if (
            entry.minimum_idle_seconds > 0
            and time.time() - current.st_mtime < entry.minimum_idle_seconds
        ):
            # A byte budget cannot revoke the generation store's reader grace.
            # Publication and successful renewal change this directory identity
            # under the same persistent stripe held by this removal.
            return "busy"
        if entry.absent_peer is not None and (
            entry.absent_peer.exists() or entry.absent_peer.is_symlink()
        ):
            return "busy"
        for companion, observed in entry.companions:
            try:
                companion_current = companion.lstat()
            except FileNotFoundError:
                return "busy"
            if not _same_cache_generation(companion_current, observed):
                return "busy"
        if dry_run:
            return "removed"
        if namespace is not None:
            # A replaced name must never promote a file eviction into a
            # recursive deletion. Keep the namespace, lock and poison lineage.
            if not unlink_owned_file(entry.path, current):
                return "busy"
        elif entry.retirement_scope is not None:
            try:
                durable_remove_path(
                    entry.path,
                    retirement_scope=entry.retirement_scope,
                    reclaim_existing=not retirement_prepared,
                )
            except ValueError:
                # Malformed/changed retirement residue stays as evidence. It
                # must fail this entry without abandoning unrelated eviction.
                return "failed"
        elif _is_direct_directory(entry.path):
            try:
                shutil.rmtree(entry.path, ignore_errors=False)
            except FileNotFoundError:
                pass
        else:
            entry.path.unlink(missing_ok=True)
            for companion, _ in entry.companions:
                companion.unlink(missing_ok=True)
        return "failed" if entry.path.exists() or entry.path.is_symlink() else "removed"
    except OSError:
        return "failed"
    finally:
        if lock_handle is not None:
            _release_file_lock(lock_handle)


def _eviction_order(entry: CacheEntry) -> tuple[float, str]:
    normalized_path = os.path.normcase(os.path.normpath(os.fspath(entry.path)))
    return entry.mtime, normalized_path


def reclaim_shortfall(
    cache_root: Path,
    *,
    free_bytes: int,
    required_free_bytes: int,
    measure_free: Callable[[Path], int],
    environ: Mapping[str, str],
) -> int:
    """Retire compile-cache entries by last use during a measured shortfall.

    Every family the pruner owns takes part, oldest use first, on the cache
    root's own volume. Nothing is sized: free space is measured after each
    removal, and the sweep stops once ``required_free_bytes`` is free or the
    entries run out. A removal that measures no gain does not stop it: every
    entry is on the measured volume, and a concurrent build can take the
    freed blocks. Entry locks, reader grace and generation checks stay with
    ``_remove_entry``. A busy prune lock skips: its holder is already
    evicting. Returns free bytes.
    """
    lock_path = shared_cache_lock_path(cache_root, "prune")
    handle = _try_acquire_file_lock(lock_path)
    if handle is None:
        return free_bytes
    try:
        with _file_lock_owned_operation(handle, expected_lock_path=lock_path):
            device = cache_root.stat().st_dev
            entries = sorted(
                (
                    entry
                    for entry in _collect_entries(
                        cache_root, environ=environ, sized=False
                    )
                    if entry.metadata.st_dev == device
                ),
                key=_eviction_order,
            )
            for entry in entries:
                if free_bytes >= required_free_bytes:
                    break
                if _remove_entry(entry, False) == "removed":
                    free_bytes = measure_free(cache_root)
    finally:
        _release_file_lock(handle)
    return free_bytes


def _prune_locked(
    cache_root: Path,
    *,
    max_bytes: int | None,
    max_age_days: int | None,
    dry_run: bool,
    environ: Mapping[str, str] | None = None,
) -> PruneCompleted:
    started = time.monotonic()
    if not dry_run:
        from molt.cli.frontend_record_files import FrontendRecordFiles

        FrontendRecordFiles(cache_root).compact_index()
    entries = _collect_entries(cache_root, environ=environ)
    backend_count: Counter[Path] = Counter()
    backend_bytes: Counter[Path] = Counter()
    for entry in entries:
        if entry.backend_namespace is not None:
            tag = entry.backend_namespace.tag
            backend_count[tag] += 1
            backend_bytes[tag] += entry.size_bytes
    backend_entry_limit, backend_byte_limit = _backend_capacity(
        os.environ if environ is None else environ
    )
    backend_idle_cutoff = time.time() - _BACKEND_IDLE_SECONDS
    before_bytes = sum(item.size_bytes for item in entries)
    before_count = len(entries)
    total = before_bytes
    removed_count = removed_bytes = busy = failures = 0
    row_count = row_bytes = removed_rows = removed_row_bytes = 0
    store_failed = store_busy = store_unmigrated = False
    legacy_records: list[str] = []
    row_enabled = True
    record_batch_rows = record_batch_bytes = 0
    physical_before = physical_after = None
    checkpoint_busy = None
    store = maintenance = inventory = None
    store_errors: tuple[type[Exception], ...] = ()
    store_busy_errors: tuple[type[Exception], ...] = ()
    prepared_retirement_scopes: set[str] = set()
    with ExitStack() as stack:
        wasm_root = cache_root / RUNTIME_WASM_CACHE_DIRECTORY
        if not dry_run and _is_direct_directory(wasm_root):
            try:
                # Only the global prune lock owns this retirement scope;
                # interrupted payload reclamation is never a live family.
                reclaim_retired_paths(
                    wasm_root, retirement_scope=RUNTIME_WASM_CACHE_RETIREMENT_SCOPE
                )
                prepared_retirement_scopes.add(RUNTIME_WASM_CACHE_RETIREMENT_SCOPE)
            except (OSError, ValueError):
                failures += 1
        record_root = cache_root / SHARED_SOURCE_RECORDS_DIRECTORY
        if _is_direct_directory(record_root):
            # Keep the ordinary file-only pruner lightweight and never create a
            # database just to discover that there are no source records.
            from molt.cli.source_record_store import (
                SOURCE_RECORD_RETIREMENT_SCOPE,
                STORE_RELATIVE_PATH,
                legacy_source_record_file,
                SOURCE_RECORD_BATCH_MAX_RECORDS,
                SOURCE_RECORD_BATCH_MAX_BYTES,
                SourceRecordUnavailable,
                SourceRecordUnmigrated,
                SourceRecordBusy,
                source_record_store,
            )

            legacy_records = [
                str(leaf)
                for leaf in _children(record_root)
                if legacy_source_record_file(leaf.name)
                and leaf.is_file()
                and not leaf.is_symlink()
            ]
            if not dry_run:
                try:
                    # The global prune lock owns this retirement scope. A prior
                    # partial reclamation never leaves WAL at a new live name.
                    reclaim_retired_paths(
                        record_root, retirement_scope=SOURCE_RECORD_RETIREMENT_SCOPE
                    )
                    prepared_retirement_scopes.add(SOURCE_RECORD_RETIREMENT_SCOPE)
                except (OSError, ValueError):
                    store_failed = True
                    failures += 1
            database = cache_root / STORE_RELATIVE_PATH
            if database.is_file() and not database.is_symlink():
                record_batch_rows = SOURCE_RECORD_BATCH_MAX_RECORDS
                record_batch_bytes = SOURCE_RECORD_BATCH_MAX_BYTES
                store_errors = (SourceRecordUnavailable,)
                store_busy_errors = (SourceRecordBusy,)
                store = source_record_store(cache_root)
                physical_before = store.physical_bytes()
                try:
                    maintenance = stack.enter_context(
                        store.maintenance(dry_run=dry_run)
                    )
                    inventory = maintenance.inventory()
                    row_count, row_bytes = inventory.entries, inventory.size_bytes
                except SourceRecordBusy:
                    store_busy = True
                    maintenance = None
                except SourceRecordUnmigrated:
                    # A dry run cannot publish a virgin schema; report it rather
                    # than count a failure. A writing sweep initializes it.
                    store_unmigrated = True
                    maintenance = None
                except SourceRecordUnavailable:
                    store_failed = True
                    failures += 1
                    maintenance = None
        total += row_bytes
        before_bytes += row_bytes
        before_count += row_count
        inventory_elapsed = time.monotonic() - started

        def rows():
            nonlocal store_failed, store_busy, failures
            if maintenance is None or inventory is None:
                return
            try:
                for observed in maintenance.iter_lru(inventory):
                    if not row_enabled:
                        return
                    yield observed
            except store_busy_errors:
                store_busy = True
            except store_errors:
                store_failed = True
                failures += 1

        def order(entry):
            if isinstance(entry, CacheEntry):
                return (entry.backend_namespace is None, *_eviction_order(entry))
            assert store is not None
            return (
                True,
                entry.used_ns / 1_000_000_000,
                os.path.normcase(os.fspath(store.path / entry.kind / entry.key)),
            )

        cutoff = (
            time.time() - max_age_days * 86400
            if max_age_days is not None and max_age_days >= 0
            else None
        )
        # SQL metadata and pending CAS decisions stay bounded; no write lock
        # crosses a yield or filesystem operation. Only committed removals
        # reduce the budget. A refused observation leaves later candidates live.
        pending: list[SourceRecordMetadata] = []
        pending_bytes = 0

        def flush_rows() -> None:
            nonlocal pending_bytes, total, removed_count, removed_bytes
            nonlocal removed_rows, removed_row_bytes, busy, failures
            nonlocal store_failed, row_enabled
            if not pending:
                return
            assert maintenance is not None
            batch = tuple(pending)
            pending.clear()
            pending_bytes = 0
            try:
                outcomes = maintenance.remove(batch)
            except store_errors:
                store_failed = True
                row_enabled = False
                failures += len(batch)
                return
            for observed, outcome in zip(batch, outcomes, strict=True):
                if outcome == "removed":
                    removed_count += 1
                    removed_rows += 1
                    removed_bytes += observed.size_bytes
                    removed_row_bytes += observed.size_bytes
                    total -= observed.size_bytes
                else:
                    busy += 1

        budget_limit = max_bytes if max_bytes is not None and max_bytes >= 0 else None

        def over_budget(size: int) -> bool:
            return budget_limit is not None and size > budget_limit

        # The hot-state root (HF-942) has its own cap and keeps its volume at
        # least its record's reserve free: under that pressure its own
        # entries go first by last use, as kache trims to its cap.
        hot = hot_state(cache_root.parent)
        hot_bytes = (
            0
            if hot is None
            else sum(
                item.size_bytes
                for item in entries
                if item.path.is_relative_to(hot.root)
            )
        )

        def hot_pressure() -> bool:
            if hot is None:
                return False
            if hot_bytes > hot.budget_bytes:
                return True
            try:
                return _hot_volume_free(hot.root) < hot.reserve_bytes
            except OSError:
                return False

        for entry in heapq.merge(sorted(entries, key=order), rows(), key=order):
            is_file = isinstance(entry, CacheEntry)
            if is_file:
                flush_rows()
            elif not row_enabled:
                continue
            mtime = entry.mtime if is_file else entry.used_ns / 1e9
            namespace = entry.backend_namespace if is_file else None
            expired = cutoff is not None and mtime < cutoff
            if namespace is not None:
                expired |= (
                    mtime <= backend_idle_cutoff
                    and namespace.tag_stat.st_mtime <= backend_idle_cutoff
                ) or (
                    backend_count[namespace.tag] > backend_entry_limit
                    or backend_bytes[namespace.tag] > backend_byte_limit
                )
            hot_entry = (
                is_file and hot is not None and entry.path.is_relative_to(hot.root)
            )
            if (
                not expired
                and not (hot_entry and hot_pressure())
                and not over_budget(total - pending_bytes)
            ):
                flush_rows()
                if not over_budget(total):
                    if namespace is not None:
                        continue  # Later namespaces may still exceed their own limit.
                    if not hot_pressure():
                        break
                    continue  # Only the hot root is under pressure.
            if is_file:
                outcome = _remove_entry(
                    entry,
                    dry_run,
                    retirement_prepared=entry.retirement_scope
                    in prepared_retirement_scopes,
                )
                if outcome == "removed":
                    removed_count += 1
                    removed_bytes += entry.size_bytes
                    total -= entry.size_bytes
                    if namespace is not None:
                        backend_count[namespace.tag] -= 1
                        backend_bytes[namespace.tag] -= entry.size_bytes
                    if hot_entry:
                        hot_bytes -= entry.size_bytes
                else:
                    busy += outcome == "busy"
                    failures += outcome == "failed"
                continue
            if pending and pending_bytes + entry.size_bytes > record_batch_bytes:
                flush_rows()
                if not row_enabled:
                    continue
            pending.append(entry)
            pending_bytes += entry.size_bytes
            if (
                len(pending) >= record_batch_rows
                or pending_bytes >= record_batch_bytes
                or (budget_limit is not None and not over_budget(total - pending_bytes))
            ):
                flush_rows()
        flush_rows()
        if maintenance is not None:
            try:
                # Later sweeps must continue bounded freelist reclamation even
                # when this sweep selected no new rows for removal.
                maintenance.reclaim()
                checkpoint_busy = maintenance.checkpoint_busy
            except store_errors:
                store_failed = True
                failures += 1
    if store is not None:
        physical_after = store.physical_bytes()
    from molt.file_locks import retire_unheld_lock_files

    # The retired per-key names live in the cache's own lock directory, where
    # producers wrote them before the stripes and the hot-state root.
    retired_locks, _kept = retire_unheld_lock_files(
        cache_root / "locks",
        RETIRED_CACHE_LOCK_NAMES,
        min_idle_s=RETIRED_LOCK_MIN_IDLE_S,
        apply=not dry_run,
    )
    return {
        "retired_lock_files_removed": retired_locks,
        "status": "completed",
        "cache_root": str(cache_root),
        "entries_before": before_count,
        "inventory_elapsed_seconds": inventory_elapsed,
        "elapsed_seconds": time.monotonic() - started,
        "entries_removed": removed_count,
        "entries_remaining": before_count - removed_count,
        "entries_busy": busy,
        "entries_failed": failures,
        "bytes_before": before_bytes,
        "bytes_remaining": total,
        "bytes_removed": removed_bytes,
        "bytes_removed_human": _format_bytes(removed_bytes),
        "bytes_basis": "file-bytes-plus-source-record-payload-bytes",
        "source_records_before": row_count,
        "source_records_removed": removed_rows,
        "source_record_payload_bytes_before": row_bytes,
        "source_record_payload_bytes_removed": removed_row_bytes,
        "source_record_physical_before": physical_before,
        "source_record_physical_after": physical_after,
        "source_record_maintenance_failed": store_failed,
        "source_record_maintenance_busy": store_busy,
        "source_record_store_unmigrated": store_unmigrated,
        "source_record_checkpoint_busy": checkpoint_busy,
        "protected_state": [
            str(path) for path in protected_cache_roots(cache_root, environ=environ)
        ],
        "legacy_source_record_state": legacy_records,
        "legacy_native_state": [
            str(path) for path in _children(cache_root) if _legacy_native_entry(path)
        ]
        + [
            str(path)
            for path in (
                _children(cache_root / NATIVE_STDLIB_OBJECT_CACHE_DIRECTORY)
                if _is_direct_directory(
                    cache_root / NATIVE_STDLIB_OBJECT_CACHE_DIRECTORY
                )
                else []
            )
            if len(path.name) == 2 and all(c in "0123456789abcdef" for c in path.name)
        ],
    }


def reclaim_source_record_backlog(
    cache_root: Path,
    *,
    owned_roots: tuple[Path, ...],
    device: int,
    deadline: float,
    needs_space: Callable[[], bool],
) -> bool:
    """Use an existing store's free pages without retiring cache records."""
    from molt.cli.source_record_store import (
        STORE_RELATIVE_PATH,
        SourceRecordBusy,
        source_record_store,
    )

    try:
        database = resolve_owned_path(cache_root / STORE_RELATIVE_PATH)
        if not any(database.is_relative_to(root) for root in owned_roots):
            return False
        metadata = database.stat()
    except (FileNotFoundError, ValueError):
        return False
    if not stat.S_ISREG(metadata.st_mode) or metadata.st_dev != device:
        return False
    lock = shared_cache_lock_path(cache_root, "prune")
    handle = _try_acquire_file_lock(lock)
    if handle is None:
        return False
    try:
        with _file_lock_owned_operation(handle, expected_lock_path=lock):
            if time.monotonic() >= deadline or not needs_space():
                return False
            store = source_record_store(cache_root)
            with store.maintenance(dry_run=False) as maintenance:
                attempted = False
                while time.monotonic() < deadline and needs_space():
                    attempted = True
                    # About 16 MiB at SQLite's default page size. Check the
                    # live filesystem after each bounded, checkpointed batch.
                    pages = maintenance.reclaim(pages=4096)
                    if not pages or maintenance.checkpoint_busy:
                        break
                return attempted
    except (FileNotFoundError, SourceRecordBusy):
        return False
    finally:
        _release_file_lock(handle)


def _prune(
    cache_root: Path,
    *,
    max_bytes: int | None,
    max_age_days: int | None,
    dry_run: bool,
    automatic: bool = False,
    automatic_interval_seconds: float = AUTOMATIC_PRUNE_INTERVAL_SECONDS,
    wait_for_lock: bool = False,
    environ: Mapping[str, str] | None = None,
) -> PruneCompleted | PruneSkipped:
    """Serialize inventory/eviction; foreground callers never wait.

    The persistent control lock records automatic attempts and completed sweeps.
    Automatic callers coalesce here before inventory, including failed attempts,
    and skip a sweep that any caller ran within ``automatic_interval_seconds``.
    Explicit sweeps are unthrottled; dry runs do not write retention control
    or payload state. SQLite may use its own WAL read-coordination sidecars.
    One retained background worker may wait for the same lock and recheck
    cadence after admission; it cannot leave a terminal busy epoch stranded.
    """
    if automatic and dry_run:
        raise ValueError("automatic cache retention cannot be a dry run")
    if wait_for_lock and not automatic:
        raise ValueError(
            "only a supervised automatic worker may wait for the prune lock"
        )
    lock_path = shared_cache_lock_path(cache_root, "prune")
    try:
        handle = (
            _acquire_file_lock(
                lock_path,
                timeout_s=None,
                timeout_message="cache retention lock stayed busy",
            )
            if wait_for_lock
            else _try_acquire_file_lock(lock_path, create=not dry_run)
        )
    except FileNotFoundError:
        if not dry_run:
            raise
        return _prune_locked(
            cache_root,
            max_bytes=max_bytes,
            max_age_days=max_age_days,
            dry_run=True,
            environ=environ,
        )
    if handle is None:
        return {"status": "busy", "cache_root": str(cache_root)}

    def stamp_attempt() -> None:
        handle.file.seek(0)
        handle.file.write(str(time.time()).encode("ascii"))
        handle.file.truncate()
        handle.file.flush()

    try:
        with _file_lock_owned_operation(handle, expected_lock_path=lock_path):
            if automatic:
                now = time.time()
                handle.file.seek(0)
                stamp = handle.file.read(64)
                if stamp:
                    try:
                        elapsed = now - float(stamp)
                    except ValueError:
                        elapsed = automatic_interval_seconds
                    if 0 <= elapsed < automatic_interval_seconds:
                        return {"status": "recent", "cache_root": str(cache_root)}
                # Persist admission before inventory so a failed or interrupted
                # sweep is not immediately repeated by another completed proof.
                stamp_attempt()
            try:
                with _background_disk_priority():
                    result = _prune_locked(
                        cache_root,
                        max_bytes=max_bytes,
                        max_age_days=max_age_days,
                        dry_run=dry_run,
                        environ=environ,
                    )
            except BaseException as error:
                if automatic:
                    try:
                        stamp_attempt()
                    except BaseException as stamp_error:
                        error.add_note(
                            f"cache retention completion stamp failed: {stamp_error!r}"
                        )
                raise
            if not dry_run:
                stamp_attempt()
            return result
    finally:
        _release_file_lock(handle)


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Prune Molt cache entries by age and/or total size."
    )
    parser.add_argument(
        "--cache-dir",
        default=None,
        help="Cache root to prune (default: MOLT_CACHE or platform default).",
    )
    parser.add_argument(
        "--max-gb",
        type=float,
        default=None,
        help="Maximum evictable file and source-payload budget in GiB.",
    )
    parser.add_argument(
        "--max-age-days",
        type=int,
        default=None,
        help="Delete inactive cache entries older than this age (days).",
    )
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="Compute removals without changing cached payloads.",
    )
    parser.add_argument("--automatic", action="store_true", help=argparse.SUPPRESS)
    return parser.parse_args()


def schedule_installed_retention(cache_root: Path, *, epoch: str) -> Path:
    """Launch one packaged maintenance attempt in a separate process group."""
    import subprocess

    from molt.process_spawn import detached_process_group_kwargs

    if epoch != "initial" and (not epoch.isascii() or not epoch.isdecimal()):
        raise ValueError("invalid cache retention epoch")
    cache_root = cache_root.resolve(strict=True)
    log = cache_root / "logs" / "cache_retention" / "automatic" / f"prune-{epoch}.log"
    log.parent.mkdir(parents=True, exist_ok=True)
    # Like the installed launcher, bind the known source directory explicitly
    # inside isolated Python. Ambient PYTHONPATH cannot select another compiler.
    with log.open("ab") as stream:
        subprocess.Popen(
            [
                sys.executable,
                "-I",
                "-B",
                "-c",
                "import runpy,sys; sys.path.insert(0,sys.argv.pop(1)); "
                "runpy.run_module('molt.cache_eviction',run_name='__main__',alter_sys=True)",
                str(Path(__file__).resolve().parent.parent),
                "--cache-dir",
                str(cache_root),
                "--automatic",
            ],
            stdin=subprocess.DEVNULL,
            stdout=stream,
            stderr=subprocess.STDOUT,
            **detached_process_group_kwargs(),
        )
    return log


def automatic_retention(
    environ: Mapping[str, str],
    *,
    cache_root: Path | None = None,
    min_interval_seconds: float = AUTOMATIC_PRUNE_INTERVAL_SECONDS,
    wait_for_lock: bool = False,
) -> dict[str, object] | None:
    """Apply the budget to one cache root once, as an automatic caller.

    ``cache_root`` defaults to the environment's cache (``MOLT_CACHE`` or the
    platform default); a build passes the root it actually used.

    Proof payloads and CLI builds call this after they publish their output. It
    starts no process; the canonical prune lock coalesces callers across
    checkouts, and a sweep any caller ran within ``min_interval_seconds`` skips
    this one. ``MOLT_CACHE_PRUNE=0`` disables it. Ordinary retention errors are
    returned as diagnostics, never raised into the caller's result.
    A retained background worker passes ``wait_for_lock`` so contention keeps
    its one owned attempt pending instead of consuming an unstamped epoch.
    """
    if environ.get("MOLT_CACHE_PRUNE", "1") == "0":
        return None
    try:
        root = (cache_root or _default_molt_cache(environ=environ)).resolve(
            strict=False
        )
        if not root.is_dir():
            return None
        max_gb, max_age = resolve_budget(None, None, environ)
        report = _prune(
            root,
            max_bytes=int(max_gb * 1024**3),
            max_age_days=max_age,
            dry_run=False,
            automatic=True,
            automatic_interval_seconds=min_interval_seconds,
            wait_for_lock=wait_for_lock,
            environ=environ,
        )
        # Callers keep bounded diagnostics, not a second cache inventory; the
        # canonical pruner still owns all protected-state rules.
        return {
            name: value
            for name, value in report.items()
            if name
            not in {
                "protected_state",
                "legacy_native_state",
                "legacy_source_record_state",
            }
        }
    except (OSError, ValueError, RuntimeError) as exc:
        return {"status": "failed", "error": f"{type(exc).__name__}: {exc}"}


def prune_report_lines(
    cache_root: Path,
    result: PruneCompleted | PruneSkipped,
    *,
    max_gb: float,
    max_age_days: int,
    dry_run: bool,
) -> list[str]:
    """The ``key=value`` report every explicit prune entry point prints."""
    lines = [f"cache_root={cache_root}"]
    if result["status"] != "completed":
        lines.append(f"prune.status={result['status']}")
        return lines
    lines += [
        f"policy.max_gb={max_gb}",
        f"policy.max_age_days={max_age_days}",
        f"evictable.before={_format_bytes(result['bytes_before'])}",
        f"evictable.after={_format_bytes(result['bytes_remaining'])}",
        f"protected_state.roots={len(result['protected_state'])}",
        f"legacy_native.protected={len(result['legacy_native_state'])}",
        f"legacy_source_records.protected={len(result['legacy_source_record_state'])}",
        f"inventory.elapsed_s={result['inventory_elapsed_seconds']:.6f}",
        f"prune.elapsed_s={result['elapsed_seconds']:.6f}",
        f"remaining.entries={result['entries_remaining']}",
        f"busy.entries={result['entries_busy']}",
        f"failed.entries={result['entries_failed']}",
        f"removed.entries={result['entries_removed']}",
        f"removed.bytes={result['bytes_removed_human']}",
    ]
    if (
        result["source_records_before"]
        or result["source_record_maintenance_failed"]
        or result["source_record_maintenance_busy"]
        or result["source_record_store_unmigrated"]
    ):
        lines += [
            f"policy.bytes_basis={result['bytes_basis']}",
            f"source_records.maintenance_busy={result['source_record_maintenance_busy']}",
            f"source_records.unmigrated={result['source_record_store_unmigrated']}",
            f"source_records.removed={result['source_records_removed']}",
            "source_records.removed_payload_bytes="
            f"{result['source_record_payload_bytes_removed']}",
            "source_records.maintenance_failed="
            f"{result['source_record_maintenance_failed']}",
            f"source_records.checkpoint_busy={result['source_record_checkpoint_busy']}",
        ]
        for phase, measurements in (
            ("before", result["source_record_physical_before"]),
            ("after", result["source_record_physical_after"]),
        ):
            for name, size in (measurements or {}).items():
                lines.append(f"source_records.physical_{phase}.{name}={size}")
    lines.append(f"dry_run={dry_run}")
    return lines


def main() -> int:
    args = parse_args()
    cache_root = (
        Path(args.cache_dir).expanduser().resolve()
        if args.cache_dir
        else _default_cache_root()
    )
    if args.automatic:
        from molt.default_paths import CLI_CACHE_RETENTION_INTERVAL_SECONDS

        result = automatic_retention(
            os.environ,
            cache_root=cache_root,
            min_interval_seconds=CLI_CACHE_RETENTION_INTERVAL_SECONDS,
        )
        print(json.dumps(result), flush=True)
        return int(
            result is not None
            and (result.get("status") == "failed" or bool(result.get("entries_failed")))
        )

    max_gb, max_age_days = resolve_budget(args.max_gb, args.max_age_days, os.environ)

    max_bytes = int(max_gb * (1024**3))
    result = _prune(
        cache_root,
        max_bytes=max_bytes,
        max_age_days=max_age_days,
        dry_run=args.dry_run,
    )
    for line in prune_report_lines(
        cache_root,
        result,
        max_gb=max_gb,
        max_age_days=max_age_days,
        dry_run=args.dry_run,
    ):
        print(line)
    if result["status"] != "completed":
        return 0
    return 1 if result["entries_failed"] else 0


if __name__ == "__main__":
    raise SystemExit(main())

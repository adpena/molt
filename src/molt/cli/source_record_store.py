"""Opaque, process-owned source records and their SQLite lifecycle.

Intrinsic source facts and module lowerings share this WAL database (import
scans and module analyses are immutable record files, cache frontier step 2;
step 3 moves lowerings and retires this store). Raw reads
never renew retention: consumers admit the returned bytes, then refresh the
immutable observation. Its random revision and observed use fence replacement
and concurrent reuse. Generation is provenance, not a separate retention clock.
The publisher retires least recently used rows under the SQLite write lock.
Global age and byte maintenance may release them earlier.

Corrupt stores are unavailable to this process. Their files are never unlinked:
SQLite peers may still own the database and WAL. Busy/full/read-only stores
remain optional cache misses or failed writes, with no alternate cache lane.

Inside a frontend operation, publication is queued and saved in chunked
transactions that never wait for SQLite's one writer; the operation's explicit
exit saves the rest once (``save_pending``). Outside one, a put is saved at once.
"""

from __future__ import annotations

import enum
import hashlib
import os
import re
import sqlite3
import threading
import time
from collections import deque
from collections.abc import Generator, Iterator, Sequence
from contextlib import closing, contextmanager
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Literal
from weakref import WeakValueDictionary, finalize

from molt.file_locks import (
    _FileLockHandle,
    _acquire_file_lock,
    _release_file_lock,
    _try_acquire_file_lock,
)
from molt.default_paths import (
    CACHE_MAINTENANCE_INTERVAL_SECONDS,
    SHARED_SOURCE_RECORDS_DIRECTORY,
    _default_molt_cache,
    shared_cache_lock_path,
)
from molt.storage_settings import HOST_STORAGE
from molt.sqlite_failure import SqliteFailure, classify_sqlite_failure

# Import scans and module analyses are immutable record files
# (molt.cli.frontend_record_files); the table admits only these two kinds.
RecordKind = Literal["intrinsic-facts", "module-lowering"]
SOURCE_RECORD_BATCH_MAX_RECORDS = 256
SOURCE_RECORD_BATCH_MAX_BYTES = 1 << 20
# Records queued inside a frontend operation are saved in chunks of the batch
# bounds above. A chunk is due at either bound or once its oldest record waited
# this long, so concurrent builds still see each other's work within seconds.
_PENDING_MAX_AGE_NS = 2_000_000_000
# Queued payload bytes one process holds before it drops the largest records. A
# module lowering can be several MiB; import scans are a few KiB.
_PENDING_BYTES_LIMIT = 64 << 20
# The WAL file SQLite keeps after a checkpoint resets it.
_JOURNAL_SIZE_LIMIT_BYTES = 64 << 20

# DDL identity does not encode the write protocol. Users sharing a namespace
# must retain the stamp CAS and lifetime-lease protocol; incompatible changes
# require a distinct namespace grammar or identity even when DDL is unchanged.
_SCHEMA = (
    """CREATE TABLE IF NOT EXISTS records (
        kind TEXT NOT NULL CHECK (kind IN ('intrinsic-facts', 'module-lowering')),
        key TEXT NOT NULL,
        generation TEXT NOT NULL,
        payload BLOB NOT NULL,
        revision BLOB NOT NULL,
        PRIMARY KEY (kind, key)
    )""",
    # Exact aggregate inventory scans compact SQLite-maintained lengths rather
    # than sparse payload table pages. Recency updates never touch this index.
    "CREATE INDEX IF NOT EXISTS records_payload_size ON records(length(payload))",
    # Last use lives apart from the payload. SQLite rewrites a whole row on
    # UPDATE, so a stamp in `records` rewrote every payload it renewed, with
    # 47 times the WAL bytes of this narrow table.
    """CREATE TABLE IF NOT EXISTS recency (
        kind TEXT NOT NULL,
        key TEXT NOT NULL,
        used_ns INTEGER NOT NULL,
        PRIMARY KEY (kind, key)
    ) WITHOUT ROWID""",
    "CREATE INDEX IF NOT EXISTS recency_order ON recency (used_ns, kind, key)",
    # A deleted record retires its stamp. REPLACE fires no delete trigger
    # (recursive triggers are off), and `put` writes the stamp itself.
    """CREATE TRIGGER IF NOT EXISTS records_retire_recency AFTER DELETE ON records
    BEGIN
        DELETE FROM recency WHERE kind = old.kind AND key = old.key;
    END""",
)


def _schema_identity(schema: Sequence[str]) -> str:
    return hashlib.sha256("\0".join(schema).encode("utf-8")).hexdigest()[:16]


# Schema text names the whole lifetime-protected namespace. Distinct schemas
# never migrate a peer's database or collide through independent version bumps.
_SCHEMA_DIGEST = _schema_identity(_SCHEMA)
# PRAGMA user_version is signed 32-bit; zero means uninitialized.
_SCHEMA_VERSION = int(_SCHEMA_DIGEST[:7], 16) | 1
_STORE_NAMESPACE = _SCHEMA_DIGEST
STORE_RELATIVE_PATH = (
    Path(SHARED_SOURCE_RECORDS_DIRECTORY) / _STORE_NAMESPACE / "records.sqlite"
)
SOURCE_RECORD_RETIREMENT_SCOPE = "source-records"
_NAMESPACE = re.compile(r"(?:v(?P<version>0|[1-9][0-9]*)|(?P<digest>[0-9a-f]{16}))")
_LEGACY_FILE = re.compile(
    r"source_records(?:\.(?:v[0-9]+|[0-9a-f]{16}))?\.sqlite"
    r"(?:-wal|-shm|\.initialize\.lock)?"
)


def source_record_namespace_paths(
    cache_root: Path, namespace: str
) -> tuple[Path, Path]:
    """One namespace and its persistent lifetime lock outside its payload."""
    if _NAMESPACE.fullmatch(namespace) is None:
        raise ValueError("invalid source-record namespace")
    return (
        cache_root / SHARED_SOURCE_RECORDS_DIRECTORY / namespace,
        shared_cache_lock_path(cache_root, f"source-records.{namespace}"),
    )


def superseded_store_namespace(name: str) -> bool:
    """Recognize a retirement candidate, never permission to unlink it.

    Retirement still requires its exclusive lifetime lease and atomic namespace
    retirement. Only known version namespaces (v1-v3) predate digest naming;
    unknown future numbered namespaces remain outside our deletion authority.
    Digest namespaces share this lifetime protocol regardless of schema order.
    """
    match = _NAMESPACE.fullmatch(name)
    if match is None:
        return False
    if match["digest"] is not None:
        return match["digest"] != _SCHEMA_DIGEST
    return 1 <= int(match["version"]) <= 3


def legacy_source_record_file(name: str) -> bool:
    """Flat stores have no lifetime protocol; inventory without unlinking."""
    return _LEGACY_FILE.fullmatch(name) is not None


_RECORD_REFRESH_NS = int(CACHE_MAINTENANCE_INTERVAL_SECONDS * 1_000_000_000)
_BUSY_TIMEOUT_SECONDS = 60.0
_PAGE_SIZE = 256
_RECORD_OBSERVATION_PREDICATE = (
    "kind = ? AND key = ? AND revision = ? AND EXISTS ("
    "SELECT 1 FROM recency AS u WHERE u.kind = records.kind"
    " AND u.key = records.key AND u.used_ns = ?)"
)
# Queued renewals held before one transaction writes them: about 150 bytes each.
_RENEWAL_BATCH_LIMIT = 4096
_RENEW_RECORD = (
    "UPDATE recency SET used_ns = :now"
    " WHERE kind = :kind AND key = :key AND used_ns = :used_ns AND EXISTS ("
    "SELECT 1 FROM records WHERE kind = :kind AND key = :key"
    " AND generation = :generation AND revision = :revision)"
)

# A renewal is keyed by its observation (kind, key, generation, revision,
# used_ns) and maps to the renewal time.
_Renewals = dict[tuple[str, str, str, bytes, int], int]

# Foreign fork children keep inherited handles inert until process exit. Even a
# PID-fenced callback must retain its argument: dropping it could invoke the
# SQLite connection's C finalizer in that child.
_INHERITED_CONNECTIONS: list[sqlite3.Connection] = []
_ConnectionResources = tuple[sqlite3.Connection, _FileLockHandle]
# A record's address: one row per (kind, key).
_RecordAddress = tuple[RecordKind, str]
# Failures a later save can cure; every other failure drops the queue.
_RETRYABLE_SAVE_FAILURES = frozenset(
    {SqliteFailure.CONTENTION, SqliteFailure.STALE_SNAPSHOT}
)
_DEFERRED_LIFETIME_RELEASES: deque[_FileLockHandle] = deque()


def _finalize_connection(resources: _ConnectionResources, pid: int) -> None:
    # GC can run while either file-lock mutex is already held on this thread.
    # SQLite may close here; Python file-lock bookkeeping must wait for normal
    # context. deque append takes no Python mutex and retains the exact lease.
    connection, lifetime = resources
    _close_connection(connection, pid, None)
    _defer_lifetime_release(lifetime)


def _defer_lifetime_release(lifetime: _FileLockHandle) -> None:
    if lifetime.owner_process_id == os.getpid():
        _DEFERRED_LIFETIME_RELEASES.append(lifetime)


def _release_deferred_lifetimes() -> None:
    # Bound one cold admission to the work observed here; concurrent GC may
    # append more owners, which a later cold admission will release.
    pending = len(_DEFERRED_LIFETIME_RELEASES)
    if not pending:
        return
    for _ in range(pending):
        try:
            lifetime = _DEFERRED_LIFETIME_RELEASES.popleft()
        except IndexError:
            break
        try:
            _release_file_lock(lifetime)
        except BaseException:
            _DEFERRED_LIFETIME_RELEASES.appendleft(lifetime)
            raise


def _close_connection(
    connection: sqlite3.Connection, pid: int, lifetime: _FileLockHandle | None
) -> None:
    if pid != os.getpid():
        _INHERITED_CONNECTIONS.append(connection)
    else:
        connection.close()
        if lifetime is not None:
            _release_file_lock(lifetime)


def _page_limit(connection: sqlite3.Connection) -> tuple[int, int]:
    (page_bytes,) = connection.execute("PRAGMA page_size").fetchone()
    return page_bytes, HOST_STORAGE.source_record_pages.bytes // page_bytes


def _begin_publication(
    connection: sqlite3.Connection, wal: Path, payload_bytes: int | None = None
) -> None:
    """Stop appending behind a long-lived snapshot. Never wait for a reader."""

    def full() -> bool:
        try:
            return wal.stat().st_size >= _JOURNAL_SIZE_LIMIT_BYTES
        except FileNotFoundError:
            return False
        except OSError as exc:
            raise sqlite3.OperationalError("cannot measure source record WAL") from exc

    if full():
        (timeout,) = connection.execute("PRAGMA busy_timeout").fetchone()
        connection.execute("PRAGMA busy_timeout = 0").close()
        try:
            connection.execute("PRAGMA wal_checkpoint(TRUNCATE)").close()
        finally:
            connection.execute(f"PRAGMA busy_timeout = {timeout}").close()
    connection.execute("BEGIN IMMEDIATE").close()
    # A competing publisher may have filled the journal while we waited.
    try:
        if full():
            raise sqlite3.OperationalError("source record WAL pinned by a reader")
        _reserve_pages(connection, payload_bytes)
    except BaseException:
        if connection.in_transaction:
            connection.execute("ROLLBACK").close()
        raise


def _reserve_pages(connection: sqlite3.Connection, payload_bytes: int | None) -> None:
    """Reuse freed pages before extending the database. SQLite enforces the
    physical ceiling, including page splits and index updates. A failed insert
    rolls back its evictions with the rest of the write transaction.
    """
    # A page ceiling belongs to a connection. SQLite raises a requested
    # ceiling to the current file size. Tighten it again under the writer
    # lock after reclamation, preserving any stricter connection limit.
    page_bytes, limit = _page_limit(connection)
    (ceiling,) = connection.execute("PRAGMA max_page_count").fetchone()
    if ceiling > limit:
        (ceiling,) = connection.execute(f"PRAGMA max_page_count = {limit}").fetchone()
    if ceiling > limit:
        if connection.execute("PRAGMA auto_vacuum").fetchone() != (2,):
            raise sqlite3.OperationalError(
                "source record store needs incremental vacuum"
            )
        batch = max(1, SOURCE_RECORD_BATCH_MAX_BYTES // page_bytes)
        steps = min(ceiling - limit, batch)
        _free_pages(connection, 1)
        # Fetch every row: SQLite moves one page per step. Commit only
        # this reclamation. No put or renewal was admitted.
        moved = connection.execute(f"PRAGMA incremental_vacuum({steps})").fetchall()
        if not moved:
            raise sqlite3.OperationalError("source record store could not shrink")
        connection.execute("COMMIT").close()
        raise sqlite3.OperationalError(
            "source record publication yielded to reclamation"
        )
    if payload_bytes is None:
        return
    (pages,) = connection.execute("PRAGMA page_count").fetchone()
    # Keep one batch available for indexes and partially occupied pages.
    needed = (
        payload_bytes + SOURCE_RECORD_BATCH_MAX_BYTES + page_bytes - 1
    ) // page_bytes
    if pages + needed <= limit:
        return
    if needed >= limit:
        raise sqlite3.OperationalError("source record exceeds the store budget")
    _free_pages(connection, pages + needed - limit)


def _free_pages(connection: sqlite3.Connection, required: int) -> None:
    for retired in range(SOURCE_RECORD_BATCH_MAX_RECORDS + 1):
        (free,) = connection.execute("PRAGMA freelist_count").fetchone()
        if free >= required:
            return
        if retired == SOURCE_RECORD_BATCH_MAX_RECORDS:
            break
        removed = connection.execute(
            "DELETE FROM records WHERE (kind,key) IN ("
            " SELECT kind,key FROM recency ORDER BY used_ns,kind,key LIMIT 1)"
        ).rowcount
        if not removed:
            break
    raise sqlite3.OperationalError("source records cannot release enough pages")


def _save_pending_chunk(
    connection: sqlite3.Connection,
    wal: Path,
    chunk: Sequence[tuple[_RecordAddress, _PendingRecord]],
    now: int,
) -> None:
    """Write one chunk of queued records in one transaction.

    Each row gets a fresh revision and its recency stamp at save time, as an
    immediate put does; a queued time would look old to the eviction fence.
    """
    _begin_publication(connection, wal, sum(len(record.payload) for _, record in chunk))
    try:
        connection.executemany(
            "INSERT OR REPLACE INTO records"
            " (kind, key, generation, payload, revision)"
            " VALUES (?, ?, ?, ?, randomblob(16))",
            [
                (kind, key, record.generation, record.payload)
                for (kind, key), record in chunk
            ],
        )
        connection.executemany(
            "INSERT OR REPLACE INTO recency (kind, key, used_ns) VALUES (?, ?, ?)",
            [(kind, key, now) for (kind, key), _record in chunk],
        )
        connection.execute("COMMIT").close()
    except BaseException:
        if connection.in_transaction:
            connection.execute("ROLLBACK").close()
        raise


@dataclass(frozen=True, slots=True)
class _PendingRecord:
    """A record queued inside a frontend operation, not yet in the database."""

    generation: str
    payload: bytes
    queued_ns: int


class SaveOutcome(enum.Enum):
    """How one save of queued records ended."""

    # Nothing was queued.
    NOTHING = enum.auto()
    # Every queued record is in the database.
    SAVED = enum.auto()
    # Another writer held the database; unsaved records stay queued.
    BUSY = enum.auto()
    # The database failed or is unavailable; unsaved records were dropped.
    FAILED = enum.auto()


@dataclass(frozen=True, slots=True)
class SaveResult:
    outcome: SaveOutcome
    saved: int
    dropped: int


def _save_renewals(
    connection: sqlite3.Connection, wal: Path, renewals: _Renewals
) -> int:
    """Write the queued renewals in one transaction; return the renewed rows.

    Cargo's ``DeferredGlobalLastUse`` saves last-use stamps the same way,
    instead of one write transaction per renewal. A renewal still applies only
    to the revision and stamp it observed. The queue is emptied first: a busy
    or failed save drops renewals, which are advisory.
    """
    if not renewals:
        return 0
    rows = [
        {
            "now": now,
            "kind": kind,
            "key": key,
            "generation": generation,
            "revision": revision,
            "used_ns": used_ns,
        }
        for (kind, key, generation, revision, used_ns), now in renewals.items()
    ]
    renewals.clear()
    _begin_publication(connection, wal)
    try:
        renewed = connection.executemany(_RENEW_RECORD, rows).rowcount
        connection.execute("COMMIT").close()
    except BaseException:
        if connection.in_transaction:
            connection.execute("ROLLBACK").close()
        raise
    return renewed


@dataclass(frozen=True, slots=True)
class SourceRecord:
    payload: bytes
    kind: RecordKind
    key: str
    generation: str
    # None for a record this process queued and has not saved: it has no row
    # revision yet, and it is newer than any recency stamp.
    revision: bytes | None
    used_ns: int
    _store: SourceRecordStore = field(repr=False, compare=False)

    def refresh(self) -> bool:
        """Queue a due observation once without waiting or reopening the store.

        True means queued, not persisted: the eventual batch can be dropped on
        contention, or its revision/recency fence can reject a stale observation.
        GC drops pending stamps; explicit close attempts one nonwaiting save.
        """
        return self._store._refresh_record(self)


@dataclass(frozen=True, slots=True)
class SourceRecordMetadata:
    """An eviction observation, containing no payload allocation."""

    kind: str
    key: str
    revision: bytes
    used_ns: int
    size_bytes: int


@dataclass(frozen=True, slots=True)
class SourceRecordInventory:
    entries: int
    size_bytes: int


class SourceRecordUnavailable(Exception):
    """Optional source-record maintenance could not qualify its database."""


class SourceRecordBusy(SourceRecordUnavailable):
    """Another SQLite connection owns a required maintenance lock."""


class SourceRecordUnmigrated(SourceRecordUnavailable):
    """A read-only sweep found a store before its first committed bootstrap."""


def _maintenance_error(error: sqlite3.Error) -> SourceRecordUnavailable:
    # Another writer owns the lock, or committed after this read began; a later
    # maintenance pass starts a new transaction and can succeed.
    if classify_sqlite_failure(error) in (
        SqliteFailure.CONTENTION,
        SqliteFailure.STALE_SNAPSHOT,
    ):
        return SourceRecordBusy("source record maintenance is busy")
    return SourceRecordUnavailable("source record maintenance is unavailable")


class SourceRecordMaintenance:
    """One nonwaiting connection for the existing global prune owner.

    Each metadata query owns one short read snapshot; a separate connection
    does current-state CAS deletes. Pages carry a fixed upper observation fence
    and an advancing key, never a read transaction across yields or file work.
    Inventory is approximate under concurrent writes; deletion always rechecks
    the observed revision and recency.
    """

    def __init__(
        self,
        connection: sqlite3.Connection,
        current: sqlite3.Connection,
        *,
        dry_run: bool,
    ) -> None:
        self._pid = os.getpid()
        self._connection = connection
        self._current = current
        self._dry_run = dry_run
        self._snapshot_closed = False
        # True also covers a checkpoint deferred by busy preceding vacuum.
        self.checkpoint_busy: bool | None = None

    @contextmanager
    def _cursor(
        self, query: str, parameters: tuple[Any, ...] = (), *, current: bool = False
    ) -> Generator[sqlite3.Cursor]:
        if self._pid != os.getpid():
            raise SourceRecordUnavailable(
                "source record maintenance belongs to another process"
            )
        cursor = None
        read_transaction = False
        try:
            if not current:
                self._connection.execute("BEGIN").close()
                read_transaction = True
                if not SourceRecordStore._schema_ready(self._connection):
                    raise SourceRecordUnavailable(
                        "source record schema is not initialized"
                    )
            cursor = (self._current if current else self._connection).execute(
                query, parameters
            )
            yield cursor
        except sqlite3.Error as exc:
            raise _maintenance_error(exc) from exc
        finally:
            if cursor is not None:
                cursor.close()
            if read_transaction and self._connection.in_transaction:
                try:
                    self._connection.execute("ROLLBACK").close()
                except sqlite3.Error as exc:
                    raise _maintenance_error(exc) from exc

    def inventory(self) -> SourceRecordInventory:
        with self._cursor(
            "SELECT count(*), coalesce(sum(length(payload)), 0)"
            " FROM records INDEXED BY records_payload_size"
        ) as cursor:
            count, size = cursor.fetchone()
        return SourceRecordInventory(count, size)

    def iter_lru(
        self, inventory: SourceRecordInventory
    ) -> Iterator[SourceRecordMetadata]:
        # The inventory count bounds examined observations even if a producer
        # inserts below the upper key or wall time moves backward. A refreshed
        # row may appear again; it consumes this same finite budget, and every
        # deletion still requires the exact revision/recency observation.
        remaining = inventory.entries
        if remaining <= 0:
            return
        with self._cursor(
            "SELECT used_ns, kind, key FROM recency"
            " ORDER BY used_ns DESC, kind DESC, key DESC LIMIT 1"
        ) as cursor:
            upper = cursor.fetchone()
        if upper is None:
            return
        after: tuple[int, str, str] | None = None
        while remaining > 0:
            parameters: tuple[Any, ...] = tuple(upper)
            query = (
                "SELECT u.kind, u.key, r.revision, u.used_ns, length(r.payload)"
                " FROM recency AS u JOIN records AS r"
                " ON r.kind = u.kind AND r.key = u.key"
                " WHERE (u.used_ns, u.kind, u.key) <= (?, ?, ?)"
            )
            if after is not None:
                query += " AND (u.used_ns, u.kind, u.key) > (?, ?, ?)"
                parameters += after
            with self._cursor(
                query + " ORDER BY u.used_ns, u.kind, u.key LIMIT ?",
                (*parameters, min(_PAGE_SIZE, remaining)),
            ) as cursor:
                rows = cursor.fetchall()
            if not rows:
                return
            remaining -= len(rows)
            for kind, key, revision, used_ns, size in rows:
                if (
                    not isinstance(kind, str)
                    or not isinstance(key, str)
                    or not isinstance(revision, bytes)
                    or len(revision) != 16
                    or type(used_ns) is not int
                    or type(size) is not int
                    or size < 0
                ):
                    raise SourceRecordUnavailable("invalid source record metadata")
                yield SourceRecordMetadata(kind, key, revision, used_ns, size)
            last = rows[-1]
            after = (last[3], last[0], last[1])

    def remove(
        self, observed: Sequence[SourceRecordMetadata]
    ) -> tuple[Literal["removed", "busy"], ...]:
        """Commit one bounded batch of observation-fenced evictions.

        A single oversized record remains evictable. No transaction or result
        escapes before commit; contention refuses the whole batch, without a
        retry. Dry-run forecasts use one read transaction and never write.
        """
        if len(observed) > SOURCE_RECORD_BATCH_MAX_RECORDS:
            raise ValueError("source record eviction batch exceeds record bound")
        batch = tuple(observed)
        if len(batch) > SOURCE_RECORD_BATCH_MAX_RECORDS:
            raise ValueError("source record eviction batch exceeds record bound")
        if not batch:
            return ()
        if any(row.size_bytes < 0 for row in batch):
            raise ValueError("source record eviction size must be nonnegative")
        if (
            len(batch) > 1
            and sum(row.size_bytes for row in batch) > SOURCE_RECORD_BATCH_MAX_BYTES
        ):
            raise ValueError("source record eviction batch exceeds payload bound")
        predicate = _RECORD_OBSERVATION_PREDICATE
        query = (
            "SELECT 1 FROM records WHERE "
            if self._dry_run
            else "DELETE FROM records WHERE "
        ) + predicate
        outcomes: list[Literal["removed", "busy"]] = []
        owns_transaction = False
        try:
            with self._cursor(
                "BEGIN" if self._dry_run else "BEGIN IMMEDIATE", current=True
            ):
                pass
            owns_transaction = True
            for row in batch:
                with self._cursor(
                    query,
                    (row.kind, row.key, row.revision, row.used_ns),
                    current=True,
                ) as cursor:
                    present = (
                        cursor.fetchone() is not None
                        if self._dry_run
                        else cursor.rowcount == 1
                    )
                    outcomes.append("removed" if present else "busy")
            with self._cursor("COMMIT", current=True):
                pass
            owns_transaction = False
            return tuple(outcomes)
        except BaseException as error:
            if owns_transaction and self._current.in_transaction:
                try:
                    with self._cursor("ROLLBACK", current=True):
                        pass
                except BaseException:
                    # A failed rollback cannot leave an admitted write owner.
                    _close_connection(self._current, self._pid, None)
                    raise
            if isinstance(error, SourceRecordBusy):
                return ("busy",) * len(batch)
            raise

    def close_snapshot(self) -> None:
        if not self._snapshot_closed:
            _close_connection(self._connection, self._pid, None)
            self._snapshot_closed = True

    def reclaim(self, *, pages: int = _PAGE_SIZE) -> int:
        if pages < 1:
            raise ValueError("source record reclamation requires a positive page limit")
        self.close_snapshot()
        reclaimed = 0
        if not self._dry_run:
            try:
                # Bound maintenance; peers keep their pages without a retry.
                with self._cursor(
                    f"PRAGMA incremental_vacuum({pages})", current=True
                ) as cursor:
                    # SQLite emits one result per step; closing early abandons
                    # the remaining bounded page work.
                    reclaimed = sum(1 for _ in cursor)
                with self._cursor(
                    "PRAGMA wal_checkpoint(TRUNCATE)", current=True
                ) as cursor:
                    row = cursor.fetchone()
                    self.checkpoint_busy = bool(row[0])
            except SourceRecordBusy:
                self.checkpoint_busy = True
        return reclaimed


class SourceRecordStore:
    """This process's connection to one shared record table."""

    def __init__(self, cache_root: Path) -> None:
        self.cache_root = cache_root
        self.namespace, self.lifetime_lock = source_record_namespace_paths(
            cache_root, _STORE_NAMESPACE
        )
        self.path = cache_root / STORE_RELATIVE_PATH
        self._wal = Path(f"{self.path}-wal")
        self._pid = os.getpid()
        self._lock = threading.Lock()
        self._connection_resources: _ConnectionResources | None = None
        self._connection_finalizer: finalize | None = None
        self._renewals: _Renewals = {}
        # Records put inside a frontend operation, saved in chunks (Cargo's
        # deferred last-use save, applied to payloads). Insertion order is the
        # save order.
        self._pending: dict[_RecordAddress, _PendingRecord] = {}
        self._pending_bytes = 0
        self._unavailable = False

    def close(self) -> None:
        """Release this process's connection; later operations may reopen it."""
        if self._pid != os.getpid():
            return
        with self._lock:
            try:
                self._save_pending_locked(wait_s=_BUSY_TIMEOUT_SECONDS)
                self._save_renewals_locked()
            finally:
                self._release_connection()
        _release_deferred_lifetimes()

    def _release_connection(self) -> None:
        self._renewals.clear()
        self._clear_pending()
        finalizer, self._connection_finalizer = self._connection_finalizer, None
        resources, self._connection_resources = self._connection_resources, None
        if finalizer is not None and finalizer.detach() is not None:
            assert resources is not None
            _close_connection(resources[0], self._pid, resources[1])

    def get(
        self, kind: RecordKind, key: str, *, generation: str, max_bytes: int | None
    ) -> SourceRecord | None:
        """Observe bytes, bounded in SQL before payload materialization.

        None explicitly selects uncapped lowering; other consumers retain their
        admitted allocation bounds. No generation or row recency changes.
        """
        if max_bytes is not None and (type(max_bytes) is not int or max_bytes < 0):
            raise ValueError("source record size bound must be nonnegative or None")
        if self._pid != os.getpid():
            return None
        with self._lock:
            pending = self._pending.get((kind, key))
        if pending is not None:
            # A queued record shadows the database row for its address: a
            # different generation or an oversized payload is a miss, never a
            # fall-through to an older row.
            if pending.generation != generation or (
                max_bytes is not None and len(pending.payload) > max_bytes
            ):
                return None
            return SourceRecord(
                pending.payload, kind, key, generation, None, pending.queued_ns, self
            )
        query = (
            "SELECT r.payload, r.revision, u.used_ns FROM records AS r"
            " JOIN recency AS u ON u.kind = r.kind AND u.key = r.key"
            " WHERE r.kind = ? AND r.key = ? AND r.generation = ?"
            " AND typeof(payload) = 'blob' AND typeof(revision) = 'blob'"
            " AND length(revision) = 16 AND typeof(used_ns) = 'integer'"
        )
        parameters: tuple[Any, ...] = (kind, key, generation)
        if max_bytes is not None:
            query += " AND length(payload) <= ?"
            parameters += (max_bytes,)

        def read(connection: sqlite3.Connection):
            cursor = connection.execute(query, parameters)
            try:
                return cursor.fetchone()
            finally:
                cursor.close()

        with self._lock:
            _ok, row = self._run(read)
        if row is None:
            return None
        return SourceRecord(row[0], kind, key, generation, row[1], row[2], self)

    def put(
        self, kind: RecordKind, key: str, payload: bytes, *, generation: str
    ) -> bool:
        if not isinstance(payload, bytes):
            raise TypeError("source record payload must be bytes")
        if self._pid != os.getpid() or len(payload) > _PENDING_BYTES_LIMIT:
            return False
        if self._pinned_by_operation():
            return self._queue(kind, key, payload, generation=generation)
        now = time.time_ns()

        def store(connection: sqlite3.Connection) -> None:
            record = _PendingRecord(generation, payload, now)
            _save_pending_chunk(connection, self._wal, [((kind, key), record)], now)

        with self._lock:
            stored, _result = self._run(store)
        return stored

    def _refresh_record(self, record: SourceRecord) -> bool:
        if self._pid != os.getpid() or record.revision is None:
            return False
        now = time.time_ns()
        if now - record.used_ns < _RECORD_REFRESH_NS:
            return False
        # Admitted bytes are already in reader custody. Advisory recency must
        # not wait behind this process's work or another SQLite writer.
        if not self._lock.acquire(blocking=False):
            return False
        try:
            # An old observation must not reopen/bootstrap a closed store only
            # to renew optional metadata. Ordinary get/put retain reopening.
            if self._connection_resources is None:
                return False

            observation = (
                record.kind,
                record.key,
                record.generation,
                record.revision,
                record.used_ns,
            )
            if observation in self._renewals:
                return False
            self._renewals[observation] = now
            if len(self._renewals) >= _RENEWAL_BATCH_LIMIT:
                self._save_renewals_locked()
            return True
        finally:
            self._lock.release()

    def save_renewals(self) -> int:
        """Attempt one nonwaiting batch; return rows actually renewed by CAS.

        Busy owners, closed stores and failed saves return zero. Failed saves
        drop advisory observations; they never reopen or bootstrap a store.
        """
        if self._pid != os.getpid() or not self._lock.acquire(blocking=False):
            return 0
        try:
            return self._save_renewals_locked()
        finally:
            self._lock.release()

    def pending_count(self) -> int:
        """Records this process queued and has not saved."""
        return len(self._pending)

    def _pinned_by_operation(self) -> bool:
        """Whether a frontend operation owns this store and will save its queue."""
        from molt.cli.cache_fingerprints import _SOURCE_TREE_FINGERPRINT_TRANSACTION

        transaction = _SOURCE_TREE_FINGERPRINT_TRANSACTION.get()
        return transaction is not None and transaction.source_records is self

    def _queue(
        self, kind: RecordKind, key: str, payload: bytes, *, generation: str
    ) -> bool:
        """Queue one record; True means queued, not persisted.

        False means the store is unusable now (as an immediate put reports).
        """
        with self._lock:
            if self._connect() is None:
                return False
            address = (kind, key)
            previous = self._pending.pop(address, None)
            if previous is not None:
                self._pending_bytes -= len(previous.payload)
            self._pending[address] = _PendingRecord(generation, payload, time.time_ns())
            self._pending_bytes += len(payload)
            self._bound_pending_locked()
            if self._pending_due_locked():
                self._save_pending_locked(wait_s=0.0)
            return True

    def _pending_due_locked(self) -> bool:
        if not self._pending:
            return False
        if (
            len(self._pending) >= SOURCE_RECORD_BATCH_MAX_RECORDS
            or self._pending_bytes >= SOURCE_RECORD_BATCH_MAX_BYTES
        ):
            return True
        oldest = next(iter(self._pending.values()))
        return time.time_ns() - oldest.queued_ns >= _PENDING_MAX_AGE_NS

    def _bound_pending_locked(self) -> None:
        """Drop the largest queued records until the queue fits its byte limit.

        A dropped record is a later cache miss, never a wrong answer. Largest
        first keeps the many small, often reused import scans.
        """
        while self._pending_bytes > _PENDING_BYTES_LIMIT and self._pending:
            address = max(
                self._pending, key=lambda item: len(self._pending[item].payload)
            )
            self._pending_bytes -= len(self._pending.pop(address).payload)

    def _clear_pending(self) -> int:
        dropped = len(self._pending)
        self._pending.clear()
        self._pending_bytes = 0
        return dropped

    def save_pending(self, *, final: bool) -> SaveResult:
        """Save queued records in chunked transactions.

        ``final`` waits for this process's lock and up to the busy timeout for
        the database writer, once per operation. Otherwise it waits for neither
        and keeps the queue on contention.
        """
        if self._pid != os.getpid():
            return SaveResult(SaveOutcome.NOTHING, 0, 0)
        if not self._lock.acquire(blocking=final):
            return SaveResult(SaveOutcome.BUSY, 0, 0)
        try:
            return self._save_pending_locked(
                wait_s=_BUSY_TIMEOUT_SECONDS if final else 0.0
            )
        finally:
            self._lock.release()

    def _next_pending_chunk(self) -> list[tuple[_RecordAddress, _PendingRecord]]:
        chunk: list[tuple[_RecordAddress, _PendingRecord]] = []
        size = 0
        for address, record in self._pending.items():
            if chunk and (
                len(chunk) >= SOURCE_RECORD_BATCH_MAX_RECORDS
                or size + len(record.payload) > SOURCE_RECORD_BATCH_MAX_BYTES
            ):
                break
            chunk.append((address, record))
            size += len(record.payload)
        return chunk

    def _save_pending_locked(self, *, wait_s: float) -> SaveResult:
        if not self._pending:
            return SaveResult(SaveOutcome.NOTHING, 0, 0)
        if self._connection_resources is None:
            return SaveResult(SaveOutcome.FAILED, 0, self._clear_pending())
        connection = self._connection_resources[0]
        saved = 0
        try:
            with closing(connection.execute("PRAGMA busy_timeout")) as cursor:
                previous_timeout = cursor.fetchone()[0]
            connection.execute(f"PRAGMA busy_timeout = {int(wait_s * 1000)}").close()
            try:
                while self._pending:
                    chunk = self._next_pending_chunk()
                    _save_pending_chunk(connection, self._wal, chunk, time.time_ns())
                    # Cleared only after COMMIT: an interrupted save keeps them.
                    for address, record in chunk:
                        del self._pending[address]
                        self._pending_bytes -= len(record.payload)
                    saved += len(chunk)
            finally:
                try:
                    connection.execute(
                        f"PRAGMA busy_timeout = {previous_timeout}"
                    ).close()
                except sqlite3.Error:
                    # Never reuse a connection with an unqualified policy.
                    self._disable()
                    raise
        except sqlite3.OperationalError as error:
            if classify_sqlite_failure(error) in _RETRYABLE_SAVE_FAILURES:
                return SaveResult(SaveOutcome.BUSY, saved, 0)
            return SaveResult(SaveOutcome.FAILED, saved, self._clear_pending())
        except sqlite3.DatabaseError:
            dropped = len(self._pending)
            self._disable()
            return SaveResult(SaveOutcome.FAILED, saved, dropped)
        return SaveResult(SaveOutcome.SAVED, saved, 0)

    def _save_renewals_locked(self) -> int:
        if not self._renewals or self._connection_resources is None:
            return 0
        connection = self._connection_resources[0]
        try:
            with closing(connection.execute("PRAGMA busy_timeout")) as cursor:
                previous_timeout = cursor.fetchone()[0]
            connection.execute("PRAGMA busy_timeout = 0").close()
            try:
                return _save_renewals(connection, self._wal, self._renewals)
            finally:
                try:
                    connection.execute(
                        f"PRAGMA busy_timeout = {previous_timeout}"
                    ).close()
                except sqlite3.Error:
                    # Never reuse a connection with an unqualified policy.
                    self._disable()
                    raise
        except sqlite3.OperationalError:
            self._renewals.clear()
            return 0
        except sqlite3.DatabaseError:
            self._disable()
            return 0

    def _run(self, operation: Any) -> tuple[bool, Any]:
        connection = self._connect()
        if connection is None:
            return False, None
        try:
            return True, operation(connection)
        except sqlite3.OperationalError:
            return False, None
        except sqlite3.DatabaseError:
            self._disable()
            return False, None

    def _connect(self) -> sqlite3.Connection | None:
        if self._pid != os.getpid() or self._unavailable:
            return None
        if self._connection_resources is not None:
            return self._connection_resources[0]
        try:
            _release_deferred_lifetimes()
            lifetime = _try_acquire_file_lock(self.lifetime_lock, shared=True)
        except OSError:
            return None
        if lifetime is None:
            return None
        connection = None
        admitted = False
        try:
            self.namespace.mkdir(parents=True, exist_ok=True)
            connection = sqlite3.connect(
                self.path,
                timeout=_BUSY_TIMEOUT_SECONDS,
                isolation_level=None,
                check_same_thread=False,
            )
            self._initialize(connection)
            resources = (connection, lifetime)
            finalizer = finalize(self, _finalize_connection, resources, self._pid)
            self._connection_resources = resources
            self._connection_finalizer = finalizer
            admitted = True
            return connection
        except (SourceRecordBusy, OSError, sqlite3.OperationalError):
            return None
        except (SourceRecordUnavailable, sqlite3.DatabaseError):
            self._disable()
            return None
        finally:
            if not admitted:
                if connection is not None:
                    connection.close()
                _release_file_lock(lifetime)

    def _initialize(self, connection: sqlite3.Connection, *, wait: bool = True) -> None:
        connection.execute("PRAGMA synchronous = NORMAL").close()
        # Per connection: the size SQLite truncates the WAL to when a checkpoint
        # resets it, so one burst does not leave a gigabyte file behind.
        connection.execute(
            f"PRAGMA journal_size_limit = {_JOURNAL_SIZE_LIMIT_BYTES}"
        ).close()
        if self._schema_ready(connection):
            return
        # WAL conversion needs an exclusive database lock outside a transaction.
        # Competing conversions can return BUSY without invoking SQLite's busy
        # handler. Serialize only this cold transition with the existing portable
        # lock authority; normal opens and all record operations use SQLite alone.
        lock_path = self.path.with_name(self.path.name + ".initialize.lock")
        if wait:
            try:
                handle = _acquire_file_lock(
                    lock_path,
                    timeout_s=_BUSY_TIMEOUT_SECONDS,
                    timeout_message="source record initialization is busy",
                )
            except RuntimeError as exc:
                if str(exc) != "source record initialization is busy":
                    raise
                raise SourceRecordBusy(str(exc)) from exc
        else:
            handle = _try_acquire_file_lock(lock_path)
            if handle is None:
                raise SourceRecordBusy("source record initialization is busy")
        try:
            if self._schema_ready(connection):
                return
            connection.execute("PRAGMA auto_vacuum = INCREMENTAL").close()
            with closing(connection.execute("PRAGMA journal_mode = WAL")) as cursor:
                if cursor.fetchone() != ("wal",):
                    raise SourceRecordUnavailable("source record WAL is unavailable")
            connection.execute("BEGIN IMMEDIATE").close()
            try:
                for statement in _SCHEMA:
                    connection.execute(statement).close()
                connection.execute(f"PRAGMA user_version = {_SCHEMA_VERSION}").close()
                connection.execute("COMMIT").close()
            except BaseException:
                if connection.in_transaction:
                    connection.execute("ROLLBACK").close()
                raise
        finally:
            _release_file_lock(handle)

    @staticmethod
    def _schema_ready(connection: sqlite3.Connection) -> bool:
        with closing(connection.execute("PRAGMA user_version")) as cursor:
            version = cursor.fetchone()[0]
        if version not in (0, _SCHEMA_VERSION):
            raise SourceRecordUnavailable("source record schema version is unsupported")
        return version == _SCHEMA_VERSION

    def _disable(self) -> None:
        self._unavailable = True
        try:
            self._release_connection()
        except sqlite3.Error:
            pass

    @contextmanager
    def maintenance(self, *, dry_run: bool) -> Generator[SourceRecordMaintenance]:
        if self._pid != os.getpid() or self._unavailable:
            raise SourceRecordUnavailable("source record store is unavailable")
        snapshot: sqlite3.Connection | None = None
        current: sqlite3.Connection | None = None
        maintenance: SourceRecordMaintenance | None = None
        lifetime = None
        implicit_close = False
        try:
            _release_deferred_lifetimes()
            lifetime = _try_acquire_file_lock(
                self.lifetime_lock, create=not dry_run, shared=True
            )
            if lifetime is None:
                raise SourceRecordBusy("source record namespace is retiring")
            current = sqlite3.connect(
                self.path.absolute().as_uri() + ("?mode=ro" if dry_run else "?mode=rw"),
                uri=True,
                timeout=0,
                isolation_level=None,
            )
            if dry_run:
                if not self._schema_ready(current):
                    raise SourceRecordUnmigrated(
                        "source record schema is not initialized"
                    )
            else:
                self._initialize(current, wait=False)
            snapshot = sqlite3.connect(
                self.path.absolute().as_uri() + "?mode=ro",
                uri=True,
                timeout=0,
                isolation_level=None,
            )
            if not self._schema_ready(snapshot):
                raise SourceRecordUnavailable("source record schema is not initialized")
            maintenance = SourceRecordMaintenance(snapshot, current, dry_run=dry_run)
            yield maintenance
        except GeneratorExit:
            # Abandoned generator contexts finalize inside arbitrary GC sites,
            # just like weakref finalizers; SQLite closes before the lease parks.
            implicit_close = True
            raise
        except SourceRecordUnavailable as exc:
            cause = exc.__cause__
            if isinstance(cause, sqlite3.DatabaseError) and not isinstance(
                cause, sqlite3.OperationalError
            ):
                with self._lock:
                    self._disable()
            raise
        except OSError as exc:
            raise SourceRecordUnavailable(
                "source record initialization is unavailable"
            ) from exc
        except sqlite3.OperationalError as exc:
            raise _maintenance_error(exc) from exc
        except sqlite3.DatabaseError as exc:
            with self._lock:
                self._disable()
            raise SourceRecordUnavailable("source record store is corrupt") from exc
        finally:
            if maintenance is not None:
                maintenance.close_snapshot()
            elif snapshot is not None:
                _close_connection(snapshot, self._pid, None)
            if current is not None:
                _close_connection(current, self._pid, None)
            if lifetime is not None:
                if implicit_close:
                    _defer_lifetime_release(lifetime)
                elif self._pid == os.getpid():
                    _release_file_lock(lifetime)

    def physical_bytes(self) -> dict[str, int | None]:
        sizes: dict[str, int | None] = {}
        allocated: int | None = 0
        for label, suffix in (("database", ""), ("wal", "-wal"), ("shm", "-shm")):
            try:
                metadata = Path(f"{self.path}{suffix}").lstat()
            except FileNotFoundError:
                sizes[label] = 0
                continue
            except OSError:
                sizes[label] = None
                allocated = None
                continue
            sizes[label] = metadata.st_size
            if allocated is not None:
                blocks = getattr(metadata, "st_blocks", None)
                allocated = None if blocks is None else allocated + blocks * 512
        sizes["allocated"] = allocated
        return sizes


_STORES: WeakValueDictionary[tuple[str, int], SourceRecordStore] = WeakValueDictionary()
_STORES_LOCK = threading.Lock()


def _after_fork() -> None:
    global _STORES_LOCK, _DEFERRED_LIFETIME_RELEASES
    _STORES_LOCK = threading.Lock()
    # File-lock fork custody already closed the inherited descriptor copies.
    _DEFERRED_LIFETIME_RELEASES = deque()


if hasattr(os, "register_at_fork"):
    os.register_at_fork(after_in_child=_after_fork)


def source_record_store(cache_root: Path) -> SourceRecordStore:
    """Share a process-owned store only while a caller still owns it."""
    key = (os.fspath(cache_root), os.getpid())
    with _STORES_LOCK:
        store = _STORES.get(key)
        if store is None:
            store = _STORES[key] = SourceRecordStore(cache_root)
    return store


def shared_source_records() -> SourceRecordStore:
    from molt.cli.cache_fingerprints import _SOURCE_TREE_FINGERPRINT_TRANSACTION

    transaction = _SOURCE_TREE_FINGERPRINT_TRANSACTION.get()
    store = transaction.source_records if transaction is not None else None
    if store is None or store._pid != os.getpid():
        root = (
            store.cache_root if store is not None else _default_molt_cache().resolve()
        )
        store = source_record_store(root)
        if transaction is not None:
            transaction.source_records = store
    return store

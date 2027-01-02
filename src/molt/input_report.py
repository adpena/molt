"""Where compiler code reports the inputs it reads
(docs/design/build_early_cutoff.md).

Readers call these functions whether or not a build is recorded; with no
recording they emit a metadata-only input-use audit event and check the sink.
While `molt.build_record` records a
build, facts go to its ledger in this process and to a per-process log in each
worker. An audit hook observes the reads no reader reports.

Lowering code imports this module, so it is part of the frontend's semantic
fingerprint: it stays small, and it imports no other Molt module at import
time.
"""

from __future__ import annotations

import errno
import json
import os
import stat
import sys
import threading
from contextlib import contextmanager
from enum import IntFlag, StrEnum
from collections.abc import Callable, Generator, Iterator, Mapping
from importlib.util import source_from_cache
from pathlib import Path
from typing import (
    TYPE_CHECKING,
    Any,
    BinaryIO,
    NamedTuple,
    Protocol,
    TypeVar,
    assert_never,
)

if TYPE_CHECKING:
    from contextlib import AbstractContextManager

    from molt.build_record_schema_generated import LateTirFacts, ListingEntry
    from molt.durable_file_identity import StatToken

# A lookup's resolved target and file type; an empty target carries the errno
# of a lookup that failed for a reason other than absence; None is absent.
ProbeOutcome = tuple[str, int] | None
ReadReceiptId = tuple[int, int]


class FileEvidence(IntFlag):
    UNBOUND = 1
    CUSTODY = 2
    CONSUMED = 4
    # A bytecode cache bound by its content digest (HF-1117). A digest sees
    # an in-flight change that a stat token cannot, so stat-based refusals
    # skip it; a different digest still refuses.
    BYTECODE = 8


class BuildOutputRole(StrEnum):
    PRIMARY = "primary"
    LINKED_WASM = "linked_wasm"


class WorkerFactKind(StrEnum):
    OBSERVED = "observed"
    FILE = "file"
    DIRECTORY = "directory"
    PROBE = "probe"
    REFUSE = "refuse"
    BUILD_OUTPUT = "build_output"
    BUILD_PRODUCTS = "build_products"
    BUILD_STAGE = "build_stage"
    READ_STARTED = "read_started"
    READ_FINISHED = "read_finished"
    CONSUMED_FILE = "consumed_file"
    BYTECODE_PENDING = "bytecode_pending"


def report_use(path: Path | str, *, kind: WorkerFactKind = WorkerFactKind.FILE) -> None:
    """Observe an input use even when its value came from a content cache.

    This metadata-only audit event neither activates build recording nor
    reopens, stats or hashes an input. The existing sink still owns byte and
    custody evidence; dependency observers need the path on every use.
    """
    sys.audit("molt.input_use", kind, path)


class _StatBindings(NamedTuple):
    token_type: type[StatToken]
    content_change_time_ns: Callable[[Path, os.stat_result], int | None] | None


_STAT_BINDINGS: _StatBindings | None = None


def _stat_bindings() -> _StatBindings:
    """What `stat_token` calls, bound once. The audit hook binds it before it
    is installed, so the hook never enters the import system (HF-1117)."""
    global _STAT_BINDINGS
    bindings = _STAT_BINDINGS
    if bindings is None:
        from molt.durable_file_identity import StatToken

        change = None
        if os.name == "nt":
            from molt.file_hashing import _windows_file_api, content_change_time_ns

            # Metadata queries must be ready before observing their own
            # imports. Otherwise a bytecode-open audit can reenter the lazy
            # binder with a partially initialized ctypes.wintypes module.
            _windows_file_api()
            change = content_change_time_ns
        bindings = _StatBindings(StatToken, change)
        _STAT_BINDINGS = bindings
    return bindings


def stat_token(
    path: Path | str, metadata: os.stat_result | None = None
) -> StatToken | None:
    """The token of ``path`` (following links), or None when it cannot be
    stated or the platform cannot report its content-change time."""
    bindings = _stat_bindings()
    try:
        metadata = metadata if metadata is not None else os.stat(path)
    except (OSError, ValueError):
        return None
    if bindings.content_change_time_ns is not None:
        change = bindings.content_change_time_ns(Path(path), metadata)
        if change is None:
            return None
    else:
        change = metadata.st_ctime_ns
    if metadata.st_ino <= 0:
        return None
    return bindings.token_type(
        metadata.st_ino,
        metadata.st_mode,
        # Windows by-name and handle metadata can report 4096 and 0 for
        # the same unchanged directory. Its allocation length is not a
        # namespace generation; retain object identity and both change clocks.
        0 if os.name == "nt" and stat.S_ISDIR(metadata.st_mode) else metadata.st_size,
        metadata.st_mtime_ns,
        change,
    )


def resolved_probe(path: Path | str) -> ProbeOutcome:
    """Resolve one lookup the way the build saw it: absent, failed with an
    errno, or a target of one file type."""
    try:
        resolved = os.path.realpath(path, strict=True)
        return resolved, stat.S_IFMT(os.stat(resolved).st_mode)
    except (FileNotFoundError, NotADirectoryError):
        return None
    except OSError as error:
        # No file can have a name that the host refuses as too long.
        if error.errno == errno.ENAMETOOLONG:
            return None
        return "", error.errno or errno.EIO
    except (RuntimeError, ValueError):
        return "", errno.ELOOP


class ImportTopologyFacts(NamedTuple):
    probes: dict[Path, ProbeOutcome]
    listings: dict[Path, tuple[ListingEntry, ...]]


class ImportTopologyEvidence(Protocol):
    """The import resolver's own validated semantic snapshot."""

    def build_record_facts(self) -> ImportTopologyFacts: ...


class FactSink(Protocol):
    """The recorder that receives facts in the recording process."""

    def file(
        self, path: Path | str, token: StatToken | None, sha256: str | None
    ) -> None: ...

    def consumed_file(
        self, path: str, token: StatToken | None, sha256: str
    ) -> None: ...

    def bytecode_pending(self, path: str) -> None: ...

    def read_started(self, receipt: ReadReceiptId, path: str) -> None: ...

    def read_finished(
        self,
        receipt: ReadReceiptId,
        path: str,
        token: StatToken | None,
        sha256: str | None,
    ) -> None: ...

    def directory(self, path: Path | str, token: StatToken | None) -> None: ...

    def probe(
        self, path: Path | str, outcome: ProbeOutcome, *, exact: bool = False
    ) -> None: ...

    def refuse(self, reason: str) -> None: ...

    def observe(self, entry: tuple[str, str]) -> None: ...

    def import_topology(self, topology: ImportTopologyEvidence) -> None: ...

    def build_output(self, role: BuildOutputRole, selection: object) -> None: ...

    def build_products(self, products: object, /) -> None: ...

    def build_result_json(self, result: str, /) -> None: ...

    def printed_warning(self, text: str, /) -> None: ...

    def late_tir(self, facts: LateTirFacts, /) -> None: ...

    def build_stage(self, stage: Path, /) -> None: ...


# Process-global, not context-local: frontend worker threads report to it.
_SINK: FactSink | None = None
# Data files a reader reports on every use; repeats cost a set lookup.
_REPORTED: set[str] = set()
# Owners of immutable captures already reported to this recording, by id. The
# value keeps each owner alive, so its id cannot name a later object.
_REPORTED_OWNERS: dict[int, object] = {}
_REPORTED_LOCK = threading.Lock()

# The audit hook sees every readable file this process opens, every directory
# it lists and every program it starts. Worker processes log their facts to
# a directory the recording process merges.
_HOOK_EVENTS = frozenset({"open", "os.listdir", "os.scandir", "subprocess.Popen"})
_HOOK_INSTALLED = False
_EXECUTABLE_CANDIDATES: Callable[..., Iterator[Any]] | None = None
_HOOK_GUARD = threading.local()
# Set in the recording process (for its workers) and in each worker (its own
# log). A worker opens its log on its first fact.
_WORKER_LOG_DIR: str | None = None
_WORKER_LOG: Any = None
_WORKER_FAILURE_SUFFIX = ".failed"
_WORKER_LOG_LOCK = threading.RLock()
_READ_CAPTURE = threading.local()
_RECORDING_SESSION: object | None = None
_READ_SEQUENCE = 0


def install_sink(sink: FactSink, log_dir: str) -> None:
    """Send this process's facts to ``sink`` and its workers' to ``log_dir``."""
    global _SINK, _WORKER_LOG_DIR, _RECORDING_SESSION
    _install_hook()
    with _REPORTED_LOCK:
        _REPORTED.clear()
        _REPORTED_OWNERS.clear()
        _WORKER_LOG_DIR = log_dir
        _SINK = sink
        _RECORDING_SESSION = object()


def remove_sink() -> None:
    global _SINK, _WORKER_LOG_DIR, _RECORDING_SESSION
    with _REPORTED_LOCK:
        _SINK = None
        _WORKER_LOG_DIR = None
        _RECORDING_SESSION = None


# Platform open(2) flags, read once at import. The audit hook runs inside
# every open(); a module attribute miss there (O_PATH does not exist on macOS)
# makes CPython 3.15 try to load a lazy submodule `os.O_PATH`, an import
# inside an "open" audit event, which aborts the interpreter.
_O_TMPFILE = getattr(os, "O_TMPFILE", 0)
_O_PATH = getattr(os, "O_PATH", 0)
_O_EVTONLY = getattr(os, "O_EVTONLY", 0)
_O_SEARCH = getattr(os, "O_SEARCH", 0)
_O_METADATA_ONLY = _O_PATH | _O_EVTONLY
_O_WRONLY, _O_RDWR, _O_CREAT, _O_EXCL, _O_TRUNC, _O_APPEND = (
    os.O_WRONLY,
    os.O_RDWR,
    os.O_CREAT,
    os.O_EXCL,
    os.O_TRUNC,
    os.O_APPEND,
)


def _reads_existing_content(flags: int) -> bool:
    # These handles grant metadata access only. Identity capture must not turn
    # a proven semantic read into an additional unbound content observation.
    if flags & _O_METADATA_ONLY:
        return False
    if _O_SEARCH and flags & _O_SEARCH == _O_SEARCH:
        return False
    # An open that creates a new file (O_CREAT|O_EXCL, or Linux's unnamed
    # O_TMPFILE) or truncates one with write access reads nothing that
    # existed before it: `tempfile` opens both ways (HF-250).
    access = flags & (_O_WRONLY | _O_RDWR)
    if (
        flags & (_O_CREAT | _O_EXCL) == _O_CREAT | _O_EXCL
        or (_O_TMPFILE and flags & _O_TMPFILE == _O_TMPFILE)
        or (access and flags & _O_TRUNC)
    ):
        return False
    return access != _O_WRONLY or bool(flags & _O_APPEND)


def _worker_json_value(value: object) -> object:
    if isinstance(value, _stat_bindings().token_type):
        return value.payload()
    raise TypeError(f"unsupported worker fact: {type(value).__name__}")


def _worker_log(entry: list[Any]) -> None:
    """Append one fact to this worker's log; a lost fact marks the log failed."""
    global _WORKER_LOG
    log_dir = _WORKER_LOG_DIR
    if log_dir is None or _SINK is not None:
        return
    name = os.path.join(log_dir, f"{os.getpid()}.jsonl")
    with _WORKER_LOG_LOCK:
        busy = getattr(_HOOK_GUARD, "busy", False)
        _HOOK_GUARD.busy = True
        try:
            if _WORKER_LOG is None:
                _WORKER_LOG = open(name, "a", encoding="utf-8")  # noqa: SIM115
            _WORKER_LOG.write(json.dumps(entry, default=_worker_json_value) + "\n")
            _WORKER_LOG.flush()
        except (OSError, TypeError, ValueError):
            try:
                open(name + _WORKER_FAILURE_SUFFIX, "ab").close()
            except OSError:
                pass
        finally:
            _HOOK_GUARD.busy = busy


def _observe(entry: tuple[str, str]) -> None:
    # The observing interpreter owns cache layout, including pycache_prefix.
    # Keep the actual read as well as its source dependency: CPython validates
    # timestamp/size or source hash, not equality of cached code with source.
    kind, name = entry
    names = (name,)
    if kind == "file" and name.endswith((".pyc", ".pyo")):
        # Actual bytecode is an input, bound by its content: what this load
        # runs. An absent cache is not one: the importer compiles the source
        # reported below, and the cache it may write is bound at record time.
        report_bytecode(name)
        try:
            source = source_from_cache(name)
        except (ValueError, NotImplementedError):
            pass  # Unmapped/sourceless bytecode remains an actual file input.
        else:
            # CPython strips the source drive under pycache_prefix on Windows:
            # C:\same\a.py and D:\same\a.py can name the very same cache.
            # No inverse can prove which source the loader stat-ed. Retain the
            # actual cache and refuse reuse rather than invent its drive.
            if os.name == "nt" and not os.path.splitdrive(source)[0]:
                refuse(f"bytecode source drive is ambiguous: {name}")
            else:
                names += (source,)
                # Explicit potential-input facts survive product-root filtering.
                # A readable-open audit is pre-syscall: absence is a probe, never
                # proof that the process created or successfully read this file.
                report_data_file(source)
    sink = _SINK
    for observed in names:
        if sink is not None:
            sink.observe((kind, observed))
        else:
            _worker_log([WorkerFactKind.OBSERVED, kind, observed])


@contextmanager
def acquiring_artifact_lock(path: Path) -> Generator[None]:
    """The shared lock uses a read-write descriptor without consuming bytes."""
    previous = getattr(_READ_CAPTURE, "lock", None)
    _READ_CAPTURE.lock = (os.fspath(path), _RECORDING_SESSION)
    try:
        yield
    finally:
        _READ_CAPTURE.lock = previous


def _audit_hook(event: str, args: tuple[Any, ...]) -> None:
    if event not in _HOOK_EVENTS or (_SINK is None and _WORKER_LOG_DIR is None):
        return
    if getattr(_HOOK_GUARD, "busy", False):
        return
    _HOOK_GUARD.busy = True
    try:
        if event == "open":
            # CPython raises every "open" event with int flags: FileIO and
            # os.open pass their open(2) flags, and the fopen-style producers
            # (_Py_fopen_obj, _Py_wfopen, readline) pass 0, a read. Flags of
            # any other type raise here and refuse the record.
            path, _mode, flags = args
            if isinstance(path, (str, bytes, os.PathLike)) and _reads_existing_content(
                flags
            ):
                name = os.path.abspath(os.fsdecode(path))
                if (
                    _mode is None
                    and flags & _O_RDWR
                    and flags & os.O_CREAT
                    and getattr(_READ_CAPTURE, "lock", None)
                    == (name, _RECORDING_SESSION)
                ):
                    return
                pending = getattr(_READ_CAPTURE, "pending", None)
                if (
                    pending is not None
                    and pending.current()
                    and pending.path == name
                    and not pending.covered_open
                ):
                    pending.covered_open = True
                else:
                    _observe(("file", name))
        elif event in ("os.listdir", "os.scandir"):
            path = args[0]
            if path is None:
                path = "."
            if isinstance(path, (str, bytes, os.PathLike)):
                name = os.path.abspath(os.fsdecode(path))
                pending = getattr(_READ_CAPTURE, "covered_scan", None)
                if (
                    event == "os.scandir"
                    and pending is not None
                    and pending[0] == name
                    and pending[1] is _RECORDING_SESSION
                ):
                    _READ_CAPTURE.covered_scan = None
                else:
                    _observe(("directory", name))
        else:
            executable, argv, cwd, env = args
            program = executable if executable is not None else (argv or [None])[0]
            if isinstance(program, (str, bytes, os.PathLike)):
                _report_program_selection(
                    os.fsdecode(program),
                    env if env is not None else os.environ,
                    Path(os.fsdecode(cwd)) if cwd is not None else Path.cwd(),
                )
    except Exception as exc:  # noqa: BLE001 - an audit hook must never break the build
        # The refusal carries its evidence: the failure and what it observed.
        subject = args[0] if args else None
        refuse(
            f"unobservable {event} event on {subject!r}: {type(exc).__name__}: {exc}"
        )
    finally:
        _HOOK_GUARD.busy = False


def _report_program_selection(
    program: str, environment: Mapping[Any, Any], cwd: Path
) -> None:
    """Report how a started program is selected, through the search authority.

    Only the audit hook calls this; `_install_hook` bound the authority.
    """
    executable_candidates = _EXECUTABLE_CANDIDATES
    if executable_candidates is None:
        raise RuntimeError("program selection reported before the audit hook")
    search: dict[str, str] = {}
    for name in ("PATH", "PATHEXT"):
        # Popen accepts str- or bytes-keyed environments (`os.environb`).
        for key in (name, name.encode()):
            try:
                value = environment.get(key)
            except TypeError:
                continue
            if value is not None:
                search[name] = os.fsdecode(value)
                break
    next(executable_candidates(program, environment=search, cwd=cwd), None)


def _install_hook() -> None:
    global _HOOK_INSTALLED
    if not _HOOK_INSTALLED:
        global _EXECUTABLE_CANDIDATES
        import sys

        # Bind everything the hook calls before it can fire: the hook never
        # enters the import system (HF-1117). A spawned worker otherwise
        # reenters a partial module (its codecs, ctypes.wintypes).
        from molt.toolchain_identity import executable_candidates

        _stat_bindings()
        _EXECUTABLE_CANDIDATES = executable_candidates
        sys.addaudithook(_audit_hook)
        _HOOK_INSTALLED = True


def _after_fork_in_child() -> None:
    """A forked child copies the parent's sink and log handle. It drops both
    and logs its own facts to the same directory."""
    global _SINK, _WORKER_LOG, _REPORTED, _REPORTED_OWNERS, _REPORTED_LOCK
    global _READ_CAPTURE, _READ_SEQUENCE, _RECORDING_SESSION, _WORKER_LOG_LOCK
    _SINK = None
    _WORKER_LOG = None
    _REPORTED = set()
    _REPORTED_OWNERS = {}
    # Another thread may have held this lock at fork; that thread does not
    # exist in the child and can never release its inherited lock.
    _REPORTED_LOCK = threading.Lock()
    _WORKER_LOG_LOCK = threading.RLock()
    _READ_CAPTURE = threading.local()
    _READ_SEQUENCE = 0
    _RECORDING_SESSION = object() if _WORKER_LOG_DIR is not None else None


if hasattr(os, "register_at_fork"):
    os.register_at_fork(after_in_child=_after_fork_in_child)


def worker_log_dir() -> str | None:
    """The directory a process pool's workers log their facts to, or None."""
    return _WORKER_LOG_DIR


def worker_initializer(log_dir: str | None) -> None:
    """ProcessPoolExecutor initializer: log this worker's facts."""
    global _WORKER_LOG_DIR, _WORKER_LOG, _RECORDING_SESSION
    if log_dir is not None:
        _install_hook()
        with _REPORTED_LOCK, _WORKER_LOG_LOCK:
            if _WORKER_LOG is not None and _WORKER_LOG_DIR != log_dir:
                _WORKER_LOG.close()
                _WORKER_LOG = None
            _REPORTED.clear()
            _REPORTED_OWNERS.clear()
            _WORKER_LOG_DIR = log_dir
            _RECORDING_SESSION = object()


def merge_worker_logs(sink: FactSink, log_dir: str) -> None:
    """Replay every worker's logged facts into ``sink``; a lost or malformed
    log refuses the record."""
    try:
        names = os.listdir(log_dir)
    except OSError:
        sink.refuse("worker read logs unavailable")
        return
    for name in names:
        if name.endswith(_WORKER_FAILURE_SUFFIX):
            sink.refuse(f"worker read log {name} lost facts")
            continue
        try:
            with open(os.path.join(log_dir, name), encoding="utf-8") as handle:
                for line in handle:
                    _merge_worker_fact(sink, json.loads(line))
        except Exception:  # noqa: BLE001 - any malformed log refuses the record
            sink.refuse(f"unreadable worker read log {name}")


def _merge_worker_fact(sink: FactSink, entry: list[Any]) -> None:
    from molt.durable_file_identity import StatToken

    kind = WorkerFactKind(entry[0])
    if kind is WorkerFactKind.OBSERVED:
        _, observed_kind, name = entry
        sink.observe((observed_kind, name))
    elif kind is WorkerFactKind.FILE:
        _, name, token, sha256 = entry
        sink.file(
            name, None if token is None else StatToken.from_payload(token), sha256
        )
    elif kind is WorkerFactKind.DIRECTORY:
        _, name, token = entry
        sink.directory(name, None if token is None else StatToken.from_payload(token))
    elif kind is WorkerFactKind.PROBE:
        _, name, outcome, exact = entry
        sink.probe(
            name, None if outcome is None else (outcome[0], outcome[1]), exact=exact
        )
    elif kind is WorkerFactKind.REFUSE:
        sink.refuse(entry[1])
    elif kind is WorkerFactKind.BUILD_OUTPUT:
        _, role, selection = entry
        sink.build_output(BuildOutputRole(role), selection)
    elif kind is WorkerFactKind.BUILD_PRODUCTS:
        sink.build_products(entry[1])
    elif kind is WorkerFactKind.BUILD_STAGE:
        sink.build_stage(Path(entry[1]))
    elif kind is WorkerFactKind.CONSUMED_FILE:
        _, name, token, sha256 = entry
        sink.consumed_file(
            name, None if token is None else StatToken.from_payload(token), sha256
        )
    elif kind is WorkerFactKind.BYTECODE_PENDING:
        sink.bytecode_pending(entry[1])
    elif kind is WorkerFactKind.READ_STARTED or kind is WorkerFactKind.READ_FINISHED:
        identity = entry[1]
        if (
            not isinstance(identity, (list, tuple))
            or len(identity) != 2
            or any(type(value) is not int or value <= 0 for value in identity)
        ):
            raise ValueError("invalid captured-read identity")
        receipt = (identity[0], identity[1])
        if kind is WorkerFactKind.READ_STARTED:
            _, _, name = entry
            sink.read_started(receipt, name)
        else:
            _, _, name, token, sha256 = entry
            sink.read_finished(
                receipt,
                name,
                None if token is None else StatToken.from_payload(token),
                sha256,
            )
    else:
        assert_never(kind)


def active() -> bool:
    """True while this process records a build or logs facts for one."""
    return _SINK is not None or _WORKER_LOG_DIR is not None


def _report_file_fact(
    path: Path | str, token: StatToken | None, sha256: str | None
) -> None:
    sink = _SINK
    if sink is not None:
        sink.file(path, token, sha256)
    else:
        _worker_log([WorkerFactKind.FILE, os.fspath(path), token, sha256])


def _report_probe_fact(
    path: Path | str, outcome: ProbeOutcome, *, exact: bool = False
) -> None:
    sink = _SINK
    if sink is not None:
        sink.probe(path, outcome, exact=exact)
    else:
        _worker_log([WorkerFactKind.PROBE, os.fspath(path), outcome, exact])


class _ReadCapture:
    """A reporting receipt for one semantic reader's owned primary open."""

    def __init__(self, path: Path):
        self.path = os.path.abspath(os.fspath(path))
        self.covered_open = False
        self.session: object | None = None
        self.sink: FactSink | None = None
        self.receipt: ReadReceiptId | None = None
        self.thread = 0
        self.previous: _ReadCapture | None = None
        self.token: StatToken | None = None
        self.sha256: str | None = None
        self.completed = False
        self.descriptor_bound = False

    def current(self) -> bool:
        return (
            self.receipt is not None
            and self.session is not None
            and self.session is _RECORDING_SESSION
            and self.receipt[0] == os.getpid()
            and self.thread == threading.get_ident()
        )

    def _invalid(self) -> None:
        reason = f"captured read crossed its recording, process or thread: {self.path}"
        if self.sink is not None:
            self.sink.refuse(reason)
        refuse(reason)

    def __enter__(self) -> _ReadCapture:
        global _READ_SEQUENCE
        with _REPORTED_LOCK:
            if not active():
                return self
            self.session = _RECORDING_SESSION
            self.sink = _SINK
            self.thread = threading.get_ident()
            _READ_SEQUENCE += 1
            self.receipt = (os.getpid(), _READ_SEQUENCE)
            self.previous = getattr(_READ_CAPTURE, "pending", None)
            if self.previous is not None and self.previous.current():
                self.previous._invalid()
                refuse("nested captured read before the primary open")
            if self.sink is not None:
                self.sink.read_started(self.receipt, self.path)
            else:
                _worker_log([WorkerFactKind.READ_STARTED, self.receipt, self.path])
            _READ_CAPTURE.pending = self
        return self

    def opened(self) -> None:
        # Native Windows CreateFileW need not raise a Python pathname event.
        # The semantic reader proves its handle; no consumer open is covered.
        if self.session is not None and not self.current():
            self._invalid()
        else:
            self.descriptor_bound = True
        if getattr(_READ_CAPTURE, "pending", None) is self:
            _READ_CAPTURE.pending = self.previous

    def complete(self, token: StatToken | None, sha256: str) -> None:
        if self.session is not None and not self.current():
            self._invalid()
            return
        if not self.descriptor_bound or self.completed:
            refuse(f"captured read has no unique bound completion: {self.path}")
            return
        self.token = token
        self.sha256 = sha256
        self.completed = True

    def __exit__(self, *error: object) -> None:
        if getattr(_READ_CAPTURE, "pending", None) is self:
            _READ_CAPTURE.pending = self.previous
        if self.receipt is None:
            return
        with _REPORTED_LOCK:
            if not self.current():
                self._invalid()
                return
            token = self.token if self.completed and error[0] is None else None
            sha256 = self.sha256 if token is not None else None
            if self.sink is not None:
                self.sink.read_finished(self.receipt, self.path, token, sha256)
            else:
                _worker_log(
                    [
                        WorkerFactKind.READ_FINISHED,
                        self.receipt,
                        self.path,
                        token,
                        sha256,
                    ]
                )


def capture_read(path: Path) -> _ReadCapture:
    return _ReadCapture(path)


_Read = TypeVar("_Read")


def read_consumed_input(
    path: Path, consume: Callable[[BinaryIO, int], tuple[_Read, str]]
) -> _Read:
    """Bind the consumed bytes to one stable read of a filesystem input."""

    selector = path.absolute()
    report_probe(selector)
    selected = selector.resolve(strict=True)
    with capture_read(selector) as receipt:
        # Preserve ordinary source-open sharing and permission behavior. Unknown
        # change-time/selection evidence refuses reuse, not source compilation.
        with open(selector, "rb") as handle:
            receipt.opened()
            before = os.fstat(handle.fileno())
            value, digest = consume(handle, before.st_size)
            after = os.fstat(handle.fileno())
            token = stat_token(selector, before)
            if (
                token is None
                or token != stat_token(selector, after)
                or token != stat_token(selector)
                or selector.resolve(strict=True) != selected
            ):
                refuse(f"source generation changed while read: {path}")
                token = None
        report_probe(selector)
        receipt.complete(token, digest)
    return value


def report_consumed_buffer(
    path: Path, content: bytes, *, previous_session: object | None = None
) -> object | None:
    """Report the immutable source value consumed from a retained snapshot.

    This covers no filesystem open. Other reads keep their own obligations.
    """
    report_use(path, kind=WorkerFactKind.CONSUMED_FILE)
    if not active():
        return None
    import hashlib

    # Acknowledgment and fact publication belong to the same recording.
    # Only the snapshot stores this marker: no global owner retains its AST.
    with _REPORTED_LOCK:
        session = _RECORDING_SESSION
        if session is None or not active():
            return None
        if previous_session is session:
            return session
        name = os.path.abspath(os.fspath(path))
        token = stat_token(name)
        digest = hashlib.sha256(content).hexdigest()
        report_probe(name)
        if _SINK is not None:
            _SINK.consumed_file(name, token, digest)
        else:
            _worker_log([WorkerFactKind.CONSUMED_FILE, name, token, digest])
        return session


def report_file(path: Path | str, sha256: str | None = None) -> None:
    """Report a file whose bytes the build used without a captured read token."""
    report_use(path)
    if active():
        _report_file_fact(path, stat_token(path), sha256)


def report_captured_file(path: Path | str, token: StatToken, sha256: str) -> None:
    """Report a file by the token captured with its digest. The pair stays
    consistent even if the file changes later; a later change only makes the
    next build's check fail."""
    report_use(path)
    if active():
        _report_file_fact(path, token, sha256)


def first_report(owner: object) -> bool:
    """True the first time this recording sees ``owner``; an immutable capture
    reused across a build reports its facts once."""
    if not active():
        return False
    with _REPORTED_LOCK:
        if id(owner) in _REPORTED_OWNERS:
            return False
        _REPORTED_OWNERS[id(owner)] = owner
        return True


def report_data_file(path: Path | str) -> None:
    """Report a lookup and, when it found a file, that file's token.

    Loaders behind process-global caches call this on every use, so a cached
    answer still names its input; a repeat costs a set lookup.
    """
    report_use(path)
    if not active():
        return
    name = os.fspath(path)
    with _REPORTED_LOCK:
        if name in _REPORTED:
            return
        _REPORTED.add(name)
    outcome = resolved_probe(name)
    _report_probe_fact(name, outcome)
    if outcome is not None and outcome[0]:
        _report_file_fact(name, stat_token(name), None)


def report_bytecode(path: Path | str) -> None:
    """Name a bytecode cache the import system opened, as a pending fact.

    This runs inside the audit hook, mid-import. The hook never enters the
    import system and reads no file: it records the path only. The ledger
    binds the cache by content after every import finished
    (`InputLedger.bind_pending_bytecode`, HF-1117).
    """
    report_use(path)
    if not active():
        return
    name = os.fspath(path)
    with _REPORTED_LOCK:
        if name in _REPORTED:
            return
        _REPORTED.add(name)
    if _SINK is not None:
        _SINK.bytecode_pending(name)
    else:
        _worker_log([WorkerFactKind.BYTECODE_PENDING, name])


def report_import_topology(topology: ImportTopologyEvidence) -> bool:
    """Retain the topology that owns the meaning of these import reads."""
    sink = _SINK
    if sink is None:
        return False
    sink.import_topology(topology)
    return True


def scan_import_directory(
    path: Path,
) -> AbstractContextManager[Iterator[os.DirEntry[str]]]:
    """Cover only the resolver's next scandir of this path.

    The caller has enrolled the owning topology. Other opens and listings,
    including another listing of the same path, remain unbound audit inputs.
    """
    return _scan_without_listing_input(path)


def scan_publication_journals(
    path: Path,
) -> AbstractContextManager[Iterator[os.DirEntry[str]]]:
    """Read the recovery namespace, whose custody is replayed under publication locks."""
    return _scan_without_listing_input(path)


def probe_directory_readable(path: Path) -> None:
    """Observe whether one entry can be read, independent of what it names."""
    with _scan_without_listing_input(path) as entries:
        next(entries, None)


def _scan_without_listing_input(
    path: Path,
) -> AbstractContextManager[Iterator[os.DirEntry[str]]]:
    pending = getattr(_READ_CAPTURE, "covered_scan", None)
    _READ_CAPTURE.covered_scan = (os.path.abspath(path), _RECORDING_SESSION)
    try:
        return os.scandir(path)
    finally:
        _READ_CAPTURE.covered_scan = pending


def report_directory(path: Path | str) -> None:
    """Report a directory the build listed or searched. An absent directory is
    an absent lookup, so creating it later is a change."""
    report_use(path, kind=WorkerFactKind.DIRECTORY)
    if not active():
        return
    token = stat_token(path)
    if token is None:
        outcome = resolved_probe(path)
        if outcome is None or not outcome[0]:
            _report_probe_fact(path, outcome)
            return
    sink = _SINK
    if sink is not None:
        sink.directory(path, token)
    else:
        _worker_log([WorkerFactKind.DIRECTORY, os.fspath(path), token])


def report_absent(path: Path | str, *, exact: bool) -> None:
    """Retain an observed absence even when a new provider has since appeared."""
    report_use(path, kind=WorkerFactKind.PROBE)
    if active():
        _report_probe_fact(path, None, exact=exact)


def report_probe(path: Path | str, *, exact: bool = False) -> ProbeOutcome:
    report_use(path, kind=WorkerFactKind.PROBE)
    if not active():
        return None
    outcome = resolved_probe(path)
    _report_probe_fact(path, outcome, exact=exact)
    return outcome


def report_build_output(
    role: BuildOutputRole, selection: Mapping[str, str | None]
) -> None:
    """Report the layout's selected coordinate for this published output role."""
    sink = _SINK
    if sink is not None:
        sink.build_output(role, dict(selection))
    else:
        _worker_log([WorkerFactKind.BUILD_OUTPUT, role, dict(selection)])


def report_build_products(
    consumer: str,
    products: Mapping[str, str],
    *,
    publication_tokens: Mapping[Path, StatToken] | None = None,
) -> dict[str, object]:
    """Report the files a successful build published beside its selected output.

    ``products`` maps each result artifact role to its absolute path, as the
    result promises them to the user; ``consumer`` is the one a user runs. A
    recorded build is current only while every product keeps its token.
    """
    payload: dict[str, object] = {"consumer": consumer, "products": dict(products)}
    if publication_tokens is not None:
        payload["publication_tokens"] = {
            os.fspath(path): token.payload()
            for path, token in publication_tokens.items()
        }
    if _SINK is not None:
        _SINK.build_products(payload)
    else:
        _worker_log([WorkerFactKind.BUILD_PRODUCTS, payload])
    return payload


def report_build_result_json(result: str) -> None:
    """Report the already rendered success from the parent build process."""
    if _SINK is not None:
        _SINK.build_result_json(result)


def report_printed_warning(text: str) -> None:
    """Report a warning as the build printed it, so that a hit prints it again."""
    if _SINK is not None:
        _SINK.printed_warning(text)


def report_late_tir(facts: LateTirFacts) -> None:
    """Report the selected output's late-TIR facts from the parent build process."""
    if _SINK is not None:
        _SINK.late_tir(facts)


def report_build_stage(stage: Path) -> None:
    """Report the publication writer's exclusively created temporary tree."""
    if _SINK is not None:
        _SINK.build_stage(stage)
    else:
        _worker_log([WorkerFactKind.BUILD_STAGE, os.fspath(stage)])


def refuse(reason: str) -> None:
    sink = _SINK
    if sink is not None:
        sink.refuse(reason)
    else:
        _worker_log([WorkerFactKind.REFUSE, reason])

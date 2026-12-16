"""Module-local syntax facts from the Rust compiler process (HF-938 R2, Q1).

Discovery asks the backend binary (``molt-backend --stdio``) for each
source's namespace declarations (the universe of names its code can spell,
its initializer bindings, its isolate spawn line and its flat callable
declarations) and its raw namespace-write summary (``PythonNamespaceSummary``,
HF-226). One request carries one discovery wave: every source the operation
expects and has not described yet. The Rust side parses each new source once,
in parallel, and keeps a content-addressed record per producer, target minor,
text, package and support selection, so a warm build reads records without
parsing.

The child speaks the daemon protocol (one JSON line each way;
``runtime/backend_protocol.toml``) and exits when its stdin closes, so it
never outlives the operation that started it.
"""

from __future__ import annotations

import atexit
import hashlib
from itertools import count
import os
import socket
import subprocess
import tempfile
import threading
import time
from collections.abc import Callable
from contextlib import contextmanager
from dataclasses import dataclass, field
from pathlib import Path
from typing import TYPE_CHECKING

import msgspec

from molt.backend_environment import environment_keys, request_environment_inputs
from molt.cli.owner_scans import ResidentOwnerScans
from molt.process_spawn import native_popen_application
from molt.backend_protocol import BACKEND_DAEMON_PROTOCOL_VERSION
from molt.backend_protocol_generated import (
    DeferredOwnerQuery,
    OwnerScansRequest,
    OwnerScansResponse,
    OwnerScanPremise,
    ModuleFunctionFacts,
    ModuleNamesFacts,
    ModulePublicationsFacts,
    ModuleSyntaxFacts,
    SourceBodyRefusal,
    NamespaceSummaryFacts,
    ProgramProjectionGroup,
    ProgramApplicationEntries,
    ProgramInitializer,
    ProgramInitializerBody,
    ProgramInitializerResult,
    ProgramInitializers,
    ProgramLoweringPlan,
    ProgramLoweringProvider,
    ProgramLoweringRequest,
    ProgramSourceInput,
    ProgramSourceLayout,
    ProgramProjections,
    LinkPrepareRequest,
    LinkPrepareResponse,
    LinkReleaseRequest,
    ProgramSplice,
    ProgramSpliceInput,
    ProgramSpliceInputs,
    ProgramRevisionRequest,
    ProgramRevisionResponse,
    SourceKey,
    StoredSourceBody,
    SyntaxFactsRequest,
    SyntaxFactsResponse,
    StdlibMember,
    SyntaxFactsSource,
    SyntaxFactsStoreRead,
    SyntaxRefusal,
)
from molt.compiler_analysis.python_namespace_graph import (
    SourceModuleNames,
    SourceModulePublications,
)
from molt.compiler_analysis.python_namespace_writes import (
    PythonNamespaceSummary,
    decode_python_namespace_write,
)
from molt.target_python import (
    _DEFAULT_TARGET_PYTHON_VERSION,
    TargetPythonVersion,
)
from molt.typed_cache import typed_cache

if TYPE_CHECKING:
    from collections.abc import Generator
    from typing import BinaryIO

    from molt.backend_daemon_custody import BackendDaemonIdentity
    from molt.backend_executable_names import CodegenBackend
    from molt.cli.rust_cpu_policy import RustCpuPolicy
    from molt.compiler_analysis.python_source_keys import (
        PythonSourceKey,
        _PythonAstDigestAdmission,
    )


class SyntaxFactsError(RuntimeError):
    """The Rust producer could not answer a wave."""


class _Response(msgspec.Struct, frozen=True, kw_only=True):
    """The daemon protocol's response envelope (hand-written until HF-994)."""

    ok: bool
    pong: bool
    held_link: bool = False
    jobs: tuple[object, ...] = ()
    error: str | None = None
    syntax_facts: SyntaxFactsResponse | None = None
    owner_scans: OwnerScansResponse | None = None
    program_revision: ProgramRevisionResponse | None = None
    source_body_records: tuple[StoredSourceBody, ...] = ()
    source_body_write_errors: int = 0
    link_prepare: LinkPrepareResponse | None = None


_ENCODER = msgspec.json.Encoder()
_RESPONSE = msgspec.json.Decoder(_Response)


class _CompilerHost:
    """The compiler connection that owns a source operation and prepared link."""

    def __init__(self, producer: SyntaxFactsProducer) -> None:
        self.program_head: tuple[int, int] | None = None
        self._held_link_supported: bool | None = None
        self._daemon = producer.daemon
        self._socket: socket.socket | None = None
        self._process: subprocess.Popen[bytes] | None = None
        self._stderr: BinaryIO | None = None
        if self._daemon is not None:
            stream = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            try:
                stream.settimeout(1.0)
                stream.connect(os.fspath(self._daemon.socket_path))
            except OSError:
                # The admitted daemon may retire before a source has been sent.
                stream.close()
                self._daemon = None
            except BaseException:
                stream.close()
                raise
            else:
                self._socket = stream
                return
        # The producer's diagnostics cannot fill a pipe during a query.
        self._stderr = tempfile.TemporaryFile()
        try:
            self._process = subprocess.Popen(
                [str(producer.binary), "--stdio"],
                executable=native_popen_application(str(producer.binary)),
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=self._stderr,
            )
        except BaseException:
            self._stderr.close()
            raise

    def request(
        self, request: SyntaxFactsRequest
    ) -> tuple[SyntaxFactsResponse, tuple[StoredSourceBody, ...], int, int, int]:
        response, sent, received = self._exchange("syntax_facts", request)
        if response.syntax_facts is None:
            raise SyntaxFactsError("the producer omitted its syntax facts")
        return (
            response.syntax_facts,
            response.source_body_records,
            sent,
            received,
            response.source_body_write_errors,
        )

    def owners(self, request: OwnerScansRequest) -> tuple[OwnerScansResponse, int, int]:
        response, sent, received = self._exchange("owner_scans", request)
        if response.owner_scans is None:
            raise SyntaxFactsError("the producer omitted its owner scans")
        return response.owner_scans, sent, received

    def program(
        self, request: ProgramRevisionRequest
    ) -> tuple[ProgramRevisionResponse, int, int]:
        response, sent, received = self._exchange("program_revision", request)
        if (
            response.program_revision is None
            or response.program_revision.revision != request.revision
        ):
            raise SyntaxFactsError(
                "the compiler omitted the requested program revision"
            )
        self.program_head = request.operation, request.revision
        return response.program_revision, sent, received

    def supports_held_link(self) -> bool:
        if self._held_link_supported is None:
            line = (
                _ENCODER.encode(
                    {"version": BACKEND_DAEMON_PROTOCOL_VERSION, "ping": True}
                )
                + b"\n"
            )
            response, _ = self._exchange_line(line)
            self._held_link_supported = response.pong and response.held_link
        return self._held_link_supported

    def prepare_link(self, request: LinkPrepareRequest) -> LinkPrepareResponse:
        response, _, _ = self._exchange("link_prepare", request)
        if response.link_prepare is None:
            raise SyntaxFactsError("the compiler omitted the prepared link report")
        return response.link_prepare

    def release_link(self, generation: int) -> None:
        self._exchange("link_release", LinkReleaseRequest(generation=generation))

    def compile_link(self, request_line: bytes) -> _Response:
        response, _ = self._exchange_line(request_line)
        return response

    def _exchange(
        self,
        operation: str,
        request: SyntaxFactsRequest
        | OwnerScansRequest
        | ProgramRevisionRequest
        | LinkPrepareRequest
        | LinkReleaseRequest,
    ) -> tuple[_Response, int, int]:
        message: dict[str, object] = {
            "version": BACKEND_DAEMON_PROTOCOL_VERSION,
            operation: request,
        }
        if isinstance(request, LinkPrepareRequest):
            observation = {
                name: os.environ[name]
                for name in environment_keys("observation")
                if name in os.environ
            }
            if observation:
                message["env"] = request_environment_inputs(observation)
        line = _ENCODER.encode(message) + b"\n"
        response, received = self._exchange_line(line)
        if (
            self.program_head is not None
            and not isinstance(request, (LinkPrepareRequest, LinkReleaseRequest))
            and request.operation is not None
            and request.operation != self.program_head[0]
        ):
            self.program_head = None
        return response, len(line), received

    def _exchange_line(self, line: bytes) -> tuple[_Response, int]:
        raw: bytes | bytearray
        if self._socket is not None:
            from molt.cli.backend_execution import read_backend_daemon_frame

            assert self._daemon is not None
            frame, error = read_backend_daemon_frame(
                self._socket,
                line,
                socket_path=self._daemon.socket_path,
                shutdown_write=False,
                daemon_identity=self._daemon,
            )
            if frame is None or not frame.endswith(b"\n"):
                raise SyntaxFactsError(
                    error or "the compiler ended its connection mid-frame"
                )
            raw = frame
        else:
            process = self._process
            assert process is not None and self._stderr is not None
            assert process.stdin is not None and process.stdout is not None
            try:
                process.stdin.write(line)
                process.stdin.flush()
                raw = process.stdout.readline()
            except OSError as exc:
                raise SyntaxFactsError(
                    f"the syntax facts producer failed: {exc}"
                ) from exc
            if not raw:
                process.wait()
                self._stderr.seek(0)
                stderr = self._stderr.read()
                raise SyntaxFactsError(
                    "the syntax facts producer exited: "
                    + stderr.decode("utf-8", "replace").strip()
                )
        response = _RESPONSE.decode(raw)
        if not response.ok:
            # The daemon names every failed job and its reason in `error`
            # (`daemon_jobs_response`); a refusal without one breaks the
            # protocol and is reported with the response itself.
            reason = (response.error or "").strip() or (
                "protocol violation: a refused response gave no reason: "
                + raw.decode("utf-8", "replace").strip()[:4000]
            )
            raise SyntaxFactsError(
                f"the syntax facts producer refused the wave: {reason}"
            )
        return response, len(raw)

    def close(self) -> None:
        if self._socket is not None:
            self._socket.close()
            return
        process = self._process
        assert process is not None and self._stderr is not None
        if process.stdin is not None:
            process.stdin.close()
        try:
            process.wait(timeout=10)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()
        self._stderr.close()

    def close_inherited_streams(self) -> None:
        # Drop this process's copies without shutting down the parent connection.
        if self._socket is not None:
            self._socket.close()
        if self._process is not None:
            for stream in (self._process.stdin, self._process.stdout, self._stderr):
                if stream is not None:
                    stream.close()


class _HostSlot:
    """One owned compiler connection for the selected binary and record store.

    Tables can share that connection until the executable or daemon changes.
    A compiler that holds the prepared link stays pinned until codegen exits.
    """

    def __init__(self) -> None:
        self.lock = threading.Lock()
        self.available = threading.Condition(self.lock)
        self.pinned: _CompilerHost | None = None
        self.close_when_unpinned = False
        self.key: tuple[Path, Path | None, BackendDaemonIdentity | None] | None = None
        self.host: _CompilerHost | None = None


_HOST_SLOT = _HostSlot()


def _locked_host(slot: _HostSlot, producer: SyntaxFactsProducer) -> _CompilerHost:
    key = (producer.binary, producer.store, producer.daemon)
    while slot.pinned is not None and slot.key != key:
        slot.available.wait()
    if slot.host is None or slot.key != key:
        if slot.host is not None:
            slot.host.close()
        slot.key, slot.host = key, None
        slot.host = _CompilerHost(producer)
    return slot.host


@contextmanager
def _producer_host(producer: SyntaxFactsProducer) -> Generator[_CompilerHost]:
    """Hold the slot until the caller finishes using its child."""
    slot = _HOST_SLOT
    with slot.lock:
        yield _locked_host(slot, producer)


class _PinnedLinkHost:
    """Hold a generation across phases without holding the source query lock."""

    def __init__(self, slot: _HostSlot, host: _CompilerHost) -> None:
        self._slot = slot
        self._host = host
        self._generation: int | None = None

    @property
    def uses_resident_daemon(self) -> bool:
        return self._host._daemon is not None

    def supports_held_link(self) -> bool:
        with self._slot.lock:
            self._verify_pin()
            return self._host.supports_held_link()

    def prepare(self, request: LinkPrepareRequest) -> LinkPrepareResponse:
        with self._slot.lock:
            self._verify_pin()
            if self._generation is not None:
                raise SyntaxFactsError("the link host already holds a program")
            report = self._host.prepare_link(request)
            self._generation = report.generation
            return report

    def compile(self, request_line: bytes) -> _Response:
        with self._slot.lock:
            self._verify_pin()
            if self._generation is None:
                raise SyntaxFactsError("the link host has no prepared program")
            return self._host.compile_link(request_line)

    def _verify_pin(self) -> None:
        if self._slot.pinned is not self._host:
            raise SyntaxFactsError("the prepared compiler host was closed")


@contextmanager
def _pinned_link_host(producer: SyntaxFactsProducer) -> Generator[_PinnedLinkHost]:
    slot = _HOST_SLOT
    with slot.available:
        while slot.pinned is not None:
            slot.available.wait()
        host = _locked_host(slot, producer)
        slot.pinned = host
    session = _PinnedLinkHost(slot, host)
    try:
        yield session
    finally:
        with slot.available:
            try:
                if slot.pinned is host and session._generation is not None:
                    host.release_link(session._generation)
            finally:
                if slot.pinned is host:
                    slot.pinned = None
                    if slot.close_when_unpinned:
                        _close_locked_host(slot)
                slot.available.notify_all()


def _close_locked_host(slot: _HostSlot) -> None:
    host = slot.host
    slot.key, slot.host, slot.pinned = None, None, None
    slot.close_when_unpinned = False
    try:
        if host is not None:
            host.close()
    finally:
        slot.available.notify_all()


def close_producer_host(*, force: bool = False) -> None:
    """Close an idle producer without interrupting another build's held link."""
    slot = _HOST_SLOT
    with slot.available:
        if slot.pinned is not None and not force:
            slot.close_when_unpinned = True
            return
        _close_locked_host(slot)


def _after_fork_in_child() -> None:
    # The before hook froze I/O at a request boundary.
    slot = _HOST_SLOT
    try:
        if slot.host is not None:
            slot.host.close_inherited_streams()
    finally:
        slot.key, slot.host, slot.pinned = None, None, None
        slot.available = threading.Condition(slot.lock)
        slot.close_when_unpinned = False
        slot.lock.release()


if hasattr(os, "register_at_fork"):
    os.register_at_fork(
        before=_HOST_SLOT.lock.acquire,
        after_in_parent=_HOST_SLOT.lock.release,
        after_in_child=_after_fork_in_child,
    )
atexit.register(close_producer_host, force=True)


def text_key(text: str) -> str:
    """The store key of a source text: SHA-256 of its UTF-8 bytes."""
    return hashlib.sha256(text.encode("utf-8", "surrogatepass")).hexdigest()


@dataclass(slots=True)
class SyntaxFactsStats:
    """What the producer did for this operation: the build diagnostic."""

    waves: int = 0
    sources: int = 0
    store_reads: dict[SyntaxFactsStoreRead, int] = field(default_factory=dict)
    producer_us: int = 0
    request_bytes: int = 0
    response_bytes: int = 0
    source_body_write_errors: int = 0
    module_declaration_rows: int = 0
    module_declaration_refusals: dict[str, int] = field(default_factory=dict)
    round_trip_s: float = 0.0
    resent_text: int = 0
    owner_waves: int = 0
    owner_queries: int = 0
    owner_transfers: int = 0
    owner_consumed: int = 0
    owner_request_bytes: int = 0
    owner_round_trip_s: float = 0.0
    owner_response_bytes: int = 0
    program_waves: int = 0
    program_request_bytes: int = 0
    program_response_bytes: int = 0
    projection_queries: int = 0
    projection_hits: int = 0
    projection_installs: int = 0
    projection_layout_hits: int = 0
    owner_source_parses: int = 0
    owner_initializer_solves: int = 0
    # Callable bodies Rust lowering refused: (module path or key, refusal row).
    source_body_refusals: list[tuple[str, SourceBodyRefusal]] = field(
        default_factory=list
    )
    # Builtin loads whose binding a writer reaches: (module, name, writer).
    builtin_refusals: list[tuple[str, str, str]] = field(default_factory=list)

    def payload(self) -> dict[str, object]:
        return {
            "waves": self.waves,
            "program_waves": self.program_waves,
            "program_request_bytes": self.program_request_bytes,
            "program_response_bytes": self.program_response_bytes,
            "projection_queries": self.projection_queries,
            "projection_hits": self.projection_hits,
            "projection_installs": self.projection_installs,
            "projection_layout_hits": self.projection_layout_hits,
            "owner_waves": self.owner_waves,
            "owner_queries": self.owner_queries,
            "owner_transfers": self.owner_transfers,
            "owner_consumed": self.owner_consumed,
            "owner_request_bytes": self.owner_request_bytes,
            "owner_round_trip_ms": round(self.owner_round_trip_s * 1000, 3),
            "owner_response_bytes": self.owner_response_bytes,
            "owner_source_parses": self.owner_source_parses,
            "owner_initializer_solves": self.owner_initializer_solves,
            "sources": self.sources,
            "store_reads": dict(sorted(self.store_reads.items())),
            "producer_ms": round(self.producer_us / 1000, 3),
            "request_bytes": self.request_bytes,
            "response_bytes": self.response_bytes,
            "source_body_write_errors": self.source_body_write_errors,
            "module_declaration_rows": self.module_declaration_rows,
            "module_declaration_refusals": dict(
                sorted(self.module_declaration_refusals.items())
            ),
            "round_trip_ms": round(self.round_trip_s * 1000, 3),
            "resent_text": self.resent_text,
            "builtin_refusals": [
                {"module": module, "name": name, "writer": writer}
                for module, name, writer in self.builtin_refusals
            ],
            **self._source_body_refusals(),
        }

    def _source_body_refusals(self) -> dict[str, object]:
        by_cause: dict[str, int] = {}
        by_cause_node: dict[str, dict[str, int]] = {}
        for _, row in self.source_body_refusals:
            by_cause[row.cause] = by_cause.get(row.cause, 0) + 1
            nodes = by_cause_node.setdefault(row.cause, {})
            node = row.node or "owner"
            nodes[node] = nodes.get(node, 0) + 1
        return {
            "source_body_refusals": [
                {
                    "module": module,
                    "owner": _source_key(row.owner),
                    "cause": row.cause,
                    "node": row.node,
                }
                for module, row in self.source_body_refusals
            ],
            "source_body_refusals_by_cause": dict(sorted(by_cause.items())),
            "source_body_refusals_by_cause_node": {
                cause: dict(sorted(nodes.items()))
                for cause, nodes in sorted(by_cause_node.items())
            },
        }


def _source_key(site: SourceKey) -> PythonSourceKey:
    return (site.line, site.col, site.end_line, site.end_col, site.kind)


def _decode_namespace(facts: NamespaceSummaryFacts) -> PythonNamespaceSummary:
    """Decode the Rust summary into the domain type through its one validator."""
    return PythonNamespaceSummary(
        None if facts.own_names is None else frozenset(facts.own_names),
        tuple(
            decode_python_namespace_write(
                [
                    row.module,
                    row.name,
                    row.construct,
                    row.line,
                    _source_key(row.source_owner) if row.source_owner else None,
                    _source_key(row.source_site) if row.source_site else None,
                    None
                    if row.key_bound is None
                    else [
                        row.key_bound.prefix,
                        row.key_bound.suffix,
                        row.key_bound.minimum,
                    ],
                    list(row.initialized),
                    _source_key(row.key_source) if row.key_source else None,
                    [
                        [_source_key(item.call), item.position]
                        for item in row.borrowed_if
                    ],
                ]
            )
            for row in facts.foreign_writes
        ),
        facts.own_reflection_line,
        facts.own_namespace_line,
    )


def _decode_publications(facts: ModulePublicationsFacts) -> SourceModulePublications:
    return SourceModulePublications(
        leading_imports={row.binding: row.module for row in facts.leading_imports},
        functions={row.name: _source_key(row.key) for row in facts.functions},
        qualified_calls={
            _source_key(row.site): (row.binding, row.member)
            for row in facts.qualified_calls
        },
        module_getattr=facts.module_getattr,
    )


def _decode_names(names: ModuleNamesFacts) -> SourceModuleNames:
    return SourceModuleNames(
        frozenset(names.universe),
        frozenset(names.initializer_bindings),
        names.isolate_spawn_line,
        tuple(
            (_source_key(candidate.key), candidate.name)
            for candidate in names.callable_candidates
        ),
        names.has_star_import,
        names.initializer,
        _decode_publications(names.publications),
        names.functions,
    )


@dataclass(frozen=True, slots=True)
class SyntaxFactsProducer:
    """The backend compiler that answers and the record root it keeps."""

    binary: Path
    store: Path | None
    cache_compiler_fingerprint: str | None = None
    daemon: BackendDaemonIdentity | None = None


@dataclass(frozen=True, slots=True)
class _Pending:
    source: SyntaxFactsSource
    text: str


# A record's identity within one target minor: text key, package and sorted
# native support roots (empty for the complete source).
type _Record = tuple[str, str | None, tuple[str, ...]]
type _Slot = tuple[int, str, str | None, tuple[str, ...]]
type _TextSlot = tuple[int, str]


_OPERATIONS = count(1)


class SyntaxFactsTable:
    """The operation's syntax facts, by target minor and text key, fetched
    one wave at a time.

    ``producer`` resolves the backend compiler and the content-addressed
    record root (``None`` keeps no records) once, on the first wave.
    """

    def __init__(self, producer: Callable[[], SyntaxFactsProducer]) -> None:
        self._producer = producer
        self._operation = next(_OPERATIONS)
        self._program_operations: dict[tuple[int, str | None], int] = {}
        self.resident_owners = ResidentOwnerScans()
        self._owner_candidates: dict[_TextSlot, frozenset[PythonSourceKey]] = {}
        self._resolved: SyntaxFactsProducer | None = None
        self._fingerprint: str | None = None
        self._selected_functions: dict[
            _Slot, tuple[ModuleFunctionFacts, ...] | None
        ] = {}
        self._source_body_records: dict[_TextSlot, StoredSourceBody] = {}
        self._wire_summaries: dict[_Slot, NamespaceSummaryFacts | None] = {}
        # Declarations belong to the text, independent of its package or slice.
        self._names: dict[
            _TextSlot, SourceModuleNames | ModuleNamesFacts | SyntaxRefusal | None
        ] = {}
        self._summaries: dict[_Slot, PythonNamespaceSummary | None] = {}
        self._keys: dict[str, str] = {}
        self._pending: dict[int, dict[_Record, _Pending]] = {}
        self.stats = SyntaxFactsStats()

    def _key(self, text: str) -> str:
        key = self._keys.get(text)
        if key is None:
            key = self._keys[text] = text_key(text)
        return key

    def expect(
        self,
        text: str,
        target_python: TargetPythonVersion,
        path: Path | None = None,
        *,
        utf8_file: bool = False,
        package: str | None = None,
        support_roots: tuple[str, ...] = (),
    ) -> None:
        """Add a source to the next wave. ``utf8_file`` says ``path`` holds
        UTF-8 bytes that decode to ``text``; otherwise the text is sent.
        ``package`` and ``support_roots`` select the namespace summary."""
        minor = target_python.feature_version[1]
        key = self._key(text)
        # The producer resolves relative imports only inside a nonempty package.
        # Top-level scans can reuse the record prefetched for declarations.
        package = package or None
        record = (key, package, support_roots)
        pending = self._pending.setdefault(minor, {})
        if not self._answered((minor, *record)) and record not in pending:
            pending[record] = _Pending(
                self.source_request(
                    text,
                    path if utf8_file else None,
                    package=package,
                    support_roots=support_roots,
                ),
                text,
            )

    def _answered(self, slot: _Slot) -> bool:
        return slot in self._summaries or slot in self._wire_summaries

    def _record(
        self,
        text: str,
        target_python: TargetPythonVersion,
        path: Path | None,
        *,
        utf8_file: bool,
        package: str | None,
        support_roots: tuple[str, ...],
    ) -> _Slot:
        """The record's slot, after asking the producer if it is unanswered."""
        slot = (
            target_python.feature_version[1],
            self._key(text),
            package or None,
            support_roots,
        )
        if not self._answered(slot):
            self.expect(
                text,
                target_python,
                path,
                utf8_file=utf8_file,
                package=package,
                support_roots=support_roots,
            )
            self.flush()
            if not self._answered(slot):
                raise SyntaxFactsError("the syntax facts producer skipped a source")
        return slot

    def names(
        self,
        text: str,
        target_python: TargetPythonVersion,
        path: Path | None = None,
        *,
        utf8_file: bool = False,
    ) -> SourceModuleNames | None:
        """The source's declarations, or None when its target minor refuses it."""
        slot = (target_python.feature_version[1], self._key(text))
        if slot not in self._names:
            self._record(
                text,
                target_python,
                path,
                utf8_file=utf8_file,
                package=None,
                support_roots=(),
            )
        names = self._names[slot]
        if isinstance(names, ModuleNamesFacts):
            names = self._names[slot] = _decode_names(names)
        return names if isinstance(names, SourceModuleNames) else None

    def expect_names(
        self,
        text: str,
        target_python: TargetPythonVersion,
        path: Path,
        *,
        utf8_file: bool,
    ) -> None:
        """Queue names when no package or support view has supplied them."""
        slot = (target_python.feature_version[1], self._key(text))
        if slot not in self._names:
            self.expect(text, target_python, path, utf8_file=utf8_file)

    def source_refusal(
        self, text: str, target_python: TargetPythonVersion
    ) -> SyntaxRefusal | None:
        answer = self._names.get((target_python.feature_version[1], self._key(text)))
        return answer if isinstance(answer, SyntaxRefusal) else None

    def selected_functions(
        self,
        text: str,
        target_python: TargetPythonVersion,
        path: Path,
        *,
        utf8_file: bool,
        package: str | None,
        support_roots: tuple[str, ...],
    ) -> tuple[ModuleFunctionFacts, ...] | None:
        """The retained native support definitions for this exact source view."""
        slot = self._record(
            text,
            target_python,
            path,
            utf8_file=utf8_file,
            package=package,
            support_roots=support_roots,
        )
        return self._selected_functions.get(slot)

    def namespace_summary(
        self,
        text: str,
        target_python: TargetPythonVersion,
        path: Path | None = None,
        *,
        utf8_file: bool = False,
        package: str | None,
        support_roots: tuple[str, ...] = (),
    ) -> PythonNamespaceSummary | None:
        """The raw namespace-write summary of the source (or of its native
        support slice) under ``package``; None when the target minor's parser
        refuses the source or a support root names no top-level binding."""
        slot = self._record(
            text,
            target_python,
            path,
            utf8_file=utf8_file,
            package=package,
            support_roots=support_roots,
        )
        if slot in self._summaries:
            return self._summaries[slot]
        wire = self._wire_summaries.pop(slot)
        decoded = None if wire is None else _decode_namespace(wire)
        self._summaries[slot] = decoded
        return decoded

    def seed_namespace_summary(
        self,
        admission: _PythonAstDigestAdmission,
        text: str,
        target_python: TargetPythonVersion,
        path: Path | None = None,
        *,
        utf8_file: bool = False,
        package: str | None,
        support_roots: tuple[str, ...] = (),
    ) -> PythonNamespaceSummary:
        """Seed a scan generation's admission with its source's summary
        (``admitted_namespace_summary`` reads it)."""
        context = (target_python.feature_version, package)
        known = admission.namespace_summaries.get(context)
        if known is not None:
            return known
        summary = self.namespace_summary(
            text,
            target_python,
            path,
            utf8_file=utf8_file,
            package=package,
            support_roots=support_roots,
        )
        if summary is None:
            raise SyntaxFactsError(
                "the syntax facts producer has no namespace summary for a source"
                " the scan admitted"
            )
        admission.namespace_summaries[context] = summary
        return summary

    def producer_fingerprint(self) -> str:
        """The fingerprint of the Rust producer that answers this table: the
        discovery and publication digest (``SyntaxFactsResponse.producer``).
        Records derived from its facts are keyed by it."""
        if self._fingerprint is None:
            self._request(_DEFAULT_TARGET_PYTHON_VERSION.feature_version[1], [])
        assert self._fingerprint is not None
        return self._fingerprint

    def universe(
        self,
        text: str | None,
        target_python: TargetPythonVersion,
        path: Path | None = None,
        *,
        utf8_file: bool = False,
    ) -> frozenset[str] | None:
        """Every name a module's own code can reach in its namespace by
        spelling, or None (no projection) without a text or for a refused one."""
        if text is None:
            return None
        names = self.names(text, target_python, path, utf8_file=utf8_file)
        return None if names is None else names.universe

    def flush(self) -> None:
        """Send the pending wave: one request per target minor it names."""
        for minor in sorted(self._pending):
            pending = list(self._pending.pop(minor).values())
            if not pending:
                continue
            answered = self._request(minor, [item.source for item in pending])
            # A file whose text changed since the caller read it is described
            # from the caller's text, which is what the build compiles.
            changed = [item for item, facts in zip(pending, answered) if facts is None]
            if changed:
                self.stats.resent_text += len(changed)
                self._request(
                    minor,
                    [
                        msgspec.structs.replace(item.source, path=None, text=item.text)
                        for item in changed
                    ],
                )

    def candidate_owners(
        self, text: str, target_python: TargetPythonVersion
    ) -> frozenset[PythonSourceKey]:
        return self._owner_candidates.get(
            (target_python.feature_version[1], self._key(text)), frozenset()
        )

    def scan_owners(
        self,
        text: str,
        path: Path,
        target_python: TargetPythonVersion,
        platform: str | None,
        module_name: str,
        is_package: bool,
        package: str | None,
        premise: OwnerScanPremise,
        queries: tuple[DeferredOwnerQuery, ...],
    ) -> OwnerScansResponse:
        digest = self._key(text)
        source = SyntaxFactsSource(
            key=digest,
            path=str(path),
            text=None,
            package=package,
            support_roots=(),
        )
        from molt.compiler_analysis.python_import_scan import (
            _STATIC_SOURCE_EXECUTION_NAMES,
        )

        request = OwnerScansRequest(
            source_execution_names=tuple(sorted(_STATIC_SOURCE_EXECUTION_NAMES)),
            operation=self._operation,
            target_minor=target_python.feature_version[1],
            target_sys_platform=platform,
            module_name=module_name,
            source=source,
            is_package=is_package,
            premise=premise,
            queries=queries,
        )
        if self._resolved is None:
            self._resolved = self._producer()
        started = time.perf_counter()
        with _producer_host(self._resolved) as host:
            response, sent, received = host.owners(request)
            if response.source_missing:
                source = msgspec.structs.replace(source, text=text)
                response, retry_sent, retry_received = host.owners(
                    msgspec.structs.replace(request, source=source)
                )
                sent += retry_sent
                received += retry_received
            if (
                response.source_missing
                or response.producer != self._fingerprint
                or response.source_key != digest
                or len(response.answers) != len(queries)
            ):
                raise SyntaxFactsError(
                    "the producer returned owner scans for another source"
                )
        self.stats.owner_waves += 1
        self.stats.owner_queries += len(queries)
        self.stats.owner_source_parses += int(response.source_parsed)
        self.stats.owner_initializer_solves += response.initializer_solves
        self.stats.owner_transfers += sum(
            a.transfer is not None for a in response.answers
        )
        self.stats.owner_request_bytes += sent
        self.stats.owner_response_bytes += received
        self.stats.owner_round_trip_s += time.perf_counter() - started
        return response

    def _program_step(
        self,
        target: TargetPythonVersion,
        platform: str | None,
        *,
        sources: tuple[ProgramSourceInput, ...] = (),
        lowering: ProgramLoweringRequest | None = None,
        projections: ProgramProjections | None = None,
        splices: ProgramSpliceInputs | None = None,
        initializers: ProgramInitializers | None = None,
        application_entries: ProgramApplicationEntries | None = None,
    ) -> ProgramRevisionResponse:
        if self._resolved is None:
            self._resolved = self._producer()
        policy = target.feature_version[1], platform
        if policy not in self._program_operations:
            self._program_operations[policy] = (
                next(_OPERATIONS) if self._program_operations else self._operation
            )
        operation = self._program_operations[policy]
        with _producer_host(self._resolved) as host:
            # Tables share one child. Another table or a host restart can retire
            # its last revision between waves. Persistent segments survive both.
            head = host.program_head
            previous = head[1] if head is not None and head[0] == operation else None
            request = ProgramRevisionRequest(
                operation=operation,
                previous=previous,
                revision=1 if previous is None else previous + bool(sources),
                target_minor=policy[0],
                target_sys_platform=platform,
                changed=sources,
                withdrawn=(),
                entries=(),
                projections=projections,
                splices=splices,
                initializers=initializers,
                application_entries=application_entries,
                lowering=lowering,
            )
            response, sent, received = host.program(request)
        self.stats.program_waves += 1
        self.stats.program_request_bytes += sent
        self.stats.program_response_bytes += received
        return response

    def lowering_plan(
        self,
        target: TargetPythonVersion,
        platform: str | None,
        sources: tuple[ProgramSourceInput, ...],
        leaves: tuple[ProgramLoweringProvider, ...],
    ) -> ProgramLoweringPlan:
        result = self._program_step(
            target,
            platform,
            sources=sources,
            lowering=ProgramLoweringRequest(
                modules=tuple(source.name for source in sources),
                leaves=leaves,
                with_closures=True,
                since=None,
            ),
        ).lowering
        if result is None or result.plan is None:
            raise SyntaxFactsError("the compiler omitted the requested lowering plan")
        sources_by_name = {row.name: row.source.key for row in sources}
        if {row.name: row.source_key for row in result.plan.modules} != sources_by_name:
            raise SyntaxFactsError(
                "the lowering plan describes different source generations"
            )
        self.stats.builtin_refusals = [
            (row.name, refusal.name, refusal.writer)
            for row in result.plan.modules
            for refusal in row.builtin_refusals
        ]
        return result.plan

    def publish_application_entries(
        self,
        target: TargetPythonVersion,
        platform: str | None,
        plan: ProgramApplicationEntries,
    ) -> tuple[Path, tuple[ProgramInitializerBody, ...]]:
        from msgspec.structs import replace

        if self._resolved is None:
            self._resolved = self._producer()
        if self._resolved.store is None:
            raise SyntaxFactsError("application entries require an issuer body store")
        store = self._resolved.store.resolve()
        response = self._program_step(
            target, platform, application_entries=replace(plan, store=str(store))
        )
        if response.application_entries is None:
            raise SyntaxFactsError(
                "the compiler omitted its synthetic application bodies"
            )
        return store, response.application_entries

    def source_request(
        self,
        text: str,
        path: Path | None,
        *,
        package: str | None,
        support_roots: tuple[str, ...] = (),
    ) -> SyntaxFactsSource:
        """Describe captured text or the UTF-8 file that holds its generation."""
        return SyntaxFactsSource(
            key=self._key(text),
            path=None if path is None else str(path),
            text=text if path is None else None,
            package=package,
            support_roots=support_roots,
        )

    def publish_initializers(
        self,
        target: TargetPythonVersion,
        platform: str | None,
        modules: tuple[ProgramInitializer, ...],
        *,
        hold_for_link: bool = False,
        request_callables: bool | None = None,
        materialize: str | None = None,
    ) -> tuple[Path, tuple[ProgramInitializerResult, ...]] | None:
        if not modules:
            return None
        if self._resolved is None:
            self._resolved = self._producer()
        store = self._resolved.store
        if store is None:
            return None
        store = store.resolve()
        published = self._program_step(
            target,
            platform,
            initializers=ProgramInitializers(
                store=str(store),
                modules=modules,
                hold_for_link=hold_for_link,
                request_callables=request_callables,
                materialize=materialize,
            ),
        ).initializers
        requested = {module.context.module: module for module in modules}
        seen: set[str] = set()
        for row in published:
            authority = row.publication
            module = authority.context.module
            sample = requested.get(module)
            if (
                sample is None
                or sample.source.key != authority.source_key
                or sample.context != authority.context
                or authority.target_minor != target.feature_version[1]
                or authority.target_sys_platform != platform
                or module in seen
                or row.pending_callables is not None
                and (not request_callables or row.bodies)
            ):
                raise SyntaxFactsError(
                    "the compiler published an unrelated initializer"
                )
            seen.add(module)
        return store, published

    def source_splices(
        self,
        target: TargetPythonVersion,
        platform: str | None,
        files: tuple[ProgramSpliceInput, ...],
    ) -> dict[tuple[str, str], ProgramSplice]:
        if not files:
            return {}
        results = self._program_step(
            target, platform, splices=ProgramSpliceInputs(files=files)
        ).splices
        return {(s.prior, s.source): s for s in results}

    def source_projections(
        self,
        target: TargetPythonVersion,
        platform: str | None,
        producer: str,
        groups: tuple[ProgramProjectionGroup, ...],
    ) -> tuple[dict[tuple[str, str], str], dict[str, ProgramSourceLayout]]:
        if not groups:
            return {}, {}
        if self._resolved is None:
            self._resolved = self._producer()
        store = self._resolved.store
        response = self._program_step(
            target,
            platform,
            projections=ProgramProjections(
                producer=producer,
                store=None if store is None else str(store),
                groups=groups,
            ),
        )
        hits: dict[tuple[str, str], str] = {}
        for hit in response.projection_hits:
            if not 0 <= hit.group < len(groups):
                raise SyntaxFactsError("invalid projection group in program response")
            group = groups[hit.group]
            if group.digests or not 0 <= hit.row < len(group.records):
                raise SyntaxFactsError("invalid projection row in program response")
            hits[group.source, group.records[hit.row]] = hit.digest
        layouts: dict[str, ProgramSourceLayout] = {}
        for hit in response.layout_hits:
            if not 0 <= hit.group < len(groups) or groups[hit.group].layout is not None:
                raise SyntaxFactsError("invalid source layout in program response")
            layouts[groups[hit.group].source] = hit.locations
        self.stats.projection_layout_hits += len(layouts)
        self.stats.projection_queries += sum(
            len(g.records) for g in groups if not g.digests
        )
        self.stats.projection_hits += len(hits)
        self.stats.projection_installs += sum(len(g.digests) for g in groups)
        return hits, layouts

    def stored_source_body(
        self, text: str, target: TargetPythonVersion
    ) -> tuple[Path, str, StoredSourceBody] | None:
        minor = target.feature_version[1]
        record = self._source_body_records.get((minor, self._key(text)))
        if (
            record is None
            or self._resolved is None
            or self._resolved.store is None
            or self._fingerprint is None
        ):
            return None
        store = self._resolved.store / self._fingerprint / f"py3{minor}"
        return store, self._fingerprint, record

    def compiler_cache_fingerprint(self) -> str | None:
        if self._resolved is None:
            self._resolved = self._producer()
        return self._resolved.cache_compiler_fingerprint

    def uses_resident_daemon(self) -> bool:
        if self._resolved is None:
            self._resolved = self._producer()
        if self._resolved.daemon is None:
            return False
        with _producer_host(self._resolved) as host:
            return host._daemon is not None

    @contextmanager
    def pinned_link_host(self) -> Generator[_PinnedLinkHost]:
        if self._resolved is None:
            self._resolved = self._producer()
        with _pinned_link_host(self._resolved) as session:
            yield session

    def start(self) -> None:
        """Resolve the producer and start (or share) its child now.

        A build calls this before discovery: admitting the backend compiler
        allocates transiently, and done first that memory is reused by
        discovery instead of adding to its peak.
        """
        if self._resolved is None:
            self._resolved = self._producer()
        with _producer_host(self._resolved):
            pass

    def admit_stdlib_member(self, minor: int, member: StdlibMember) -> str:
        if self._resolved is None:
            self._resolved = self._producer()
        with _producer_host(self._resolved) as host:
            response, _, sent, received, _ = host.request(
                SyntaxFactsRequest(
                    operation=self._operation,
                    target_minor=minor,
                    store=None,
                    sources=(),
                    stdlib_member=member,
                )
            )
        self.stats.request_bytes += sent
        self.stats.response_bytes += received
        if response.member_sha256 is None or self._fingerprint not in (
            None,
            response.producer,
        ):
            raise SyntaxFactsError(
                f"{member.module}: missing or inconsistent CPython admission"
            )
        self._fingerprint = response.producer
        return response.member_sha256

    def _request(
        self, minor: int, sources: list[SyntaxFactsSource]
    ) -> list[ModuleSyntaxFacts | None]:
        if self._resolved is None:
            self._resolved = self._producer()
        producer = self._resolved
        started = time.perf_counter()
        with _producer_host(producer) as host:
            response, bodies, sent, received, body_write_errors = host.request(
                SyntaxFactsRequest(
                    operation=self._operation,
                    target_minor=minor,
                    store=None if producer.store is None else str(producer.store),
                    stdlib_member=None,
                    sources=tuple(sources),
                )
            )
        self.stats.round_trip_s += time.perf_counter() - started
        if self._fingerprint is None:
            self._fingerprint = response.producer
        elif self._fingerprint != response.producer:
            raise SyntaxFactsError(
                "the syntax facts producer changed within an operation"
            )
        saw_source = {source.key for source in sources}
        for body in bodies:
            if body.source_key not in saw_source:
                raise SyntaxFactsError("a source-body record names another source")
            slot = (minor, body.source_key)
            prior = self._source_body_records.setdefault(slot, body)
            if prior != body:
                raise SyntaxFactsError(
                    "the compiler changed a retained source-body receipt"
                )
        self.stats.request_bytes += sent
        self.stats.response_bytes += received
        self.stats.source_body_write_errors += body_write_errors
        self.stats.waves += 1
        self.stats.sources += len(sources)
        self.stats.producer_us += response.elapsed_us
        if len(response.results) != len(sources):
            raise SyntaxFactsError("the syntax facts producer skipped a source")
        out: list[ModuleSyntaxFacts | None] = []
        reads = self.stats.store_reads
        for source, result in zip(sources, response.results):
            reads[result.store] = reads.get(result.store, 0) + 1
            if result.facts is not None:
                facts = result.facts
                if (
                    facts.key != source.key
                    or facts.package != source.package
                    or facts.support_roots != source.support_roots
                    or (facts.names is None) == (facts.refusal is None)
                ):
                    raise SyntaxFactsError(
                        "the syntax facts producer misidentified or contradicted a source"
                    )
                slot = (minor, source.key, source.package, source.support_roots)
                if not self._answered(slot):
                    self._wire_summaries[slot] = facts.namespace
                    if source.support_roots:
                        self._selected_functions[slot] = facts.selected_functions
                text_slot = (minor, source.key)
                if text_slot not in self._owner_candidates:
                    self.stats.source_body_refusals.extend(
                        (source.path or source.key, row) for row in facts.body_refusals
                    )
                    self._owner_candidates[text_slot] = (
                        frozenset(map(_source_key, facts.names.transfer_owners))
                        if facts.names is not None
                        else frozenset()
                    )
                self._names.setdefault(text_slot, facts.refusal or facts.names)
            out.append(result.facts)
        return out


def build_syntax_facts_table(
    *,
    molt_root: Path,
    backend_cargo_profile: str,
    is_wasm: bool,
    codegen_backend: CodegenBackend,
    rust_cpu: RustCpuPolicy,
    cargo_timeout: float | None,
    cache_root: Path,
    daemon_target_triple: str | None = None,
) -> SyntaxFactsTable:
    """The table of one build: the exact backend compiler the build selects
    (so discovery admits no second variant) and the build's cache."""
    from molt.cli.backend_compile import (
        _backend_daemon_enabled,
        _ensure_selected_backend_binary,
        _select_backend_binary,
    )
    from molt.cli.backend_execution import resident_backend_daemon
    from molt.default_paths import syntax_facts_store_root

    def producer() -> SyntaxFactsProducer:
        selection = _select_backend_binary(
            molt_root=molt_root,
            backend_cargo_profile=backend_cargo_profile,
            is_wasm=is_wasm,
            codegen_backend=codegen_backend,
            rust_cpu=rust_cpu,
        )
        result = _ensure_selected_backend_binary(
            selection,
            molt_root=molt_root,
            cargo_timeout=cargo_timeout,
            json_output=False,
        )
        if not result or result.binary is None:
            raise SyntaxFactsError(result.message)
        daemon = (
            resident_backend_daemon(
                project_root=molt_root,
                cargo_profile=selection.cargo_profile,
                target_triple=daemon_target_triple,
                backend_features=selection.features,
                backend_bin=result.binary,
                compiler_fingerprint=result.cache_compiler_fingerprint,
                backend_binary_observation=result.binary_observation,
            )
            if daemon_target_triple is not None and _backend_daemon_enabled()
            else None
        )
        return SyntaxFactsProducer(
            result.binary,
            syntax_facts_store_root(cache_root),
            result.cache_compiler_fingerprint,
            daemon,
        )

    return SyntaxFactsTable(producer)


@typed_cache(maxsize=None)
def _default_producer() -> SyntaxFactsProducer:
    """The default producer, admitted once per process: tools and tests
    construct many resolution caches, and a build uses its own table."""
    from molt.cli.build_inputs import _resolve_backend_compiler_profile
    from molt.cli.config_resolution import _select_codegen_backend
    from molt.cli.rust_cpu_policy import resolve_rust_cpu_policy
    from molt.default_paths import _default_molt_cache
    from molt.source_root import compiler_source_root

    _profile, cargo_profile, error = _resolve_backend_compiler_profile()
    if error is not None:
        raise SyntaxFactsError(error)
    target, codegen_backend, error = _select_codegen_backend(
        "native", "auto", build_profile="dev"
    )
    if error is not None:
        raise SyntaxFactsError(error)
    rust_cpu, _warning = resolve_rust_cpu_policy(target, os.environ)
    return build_syntax_facts_table(
        molt_root=compiler_source_root(),
        backend_cargo_profile=cargo_profile,
        is_wasm=False,
        codegen_backend=codegen_backend,
        rust_cpu=rust_cpu,
        cargo_timeout=None,
        cache_root=_default_molt_cache(),
    )._producer()


def operation_syntax_facts_table(table: SyntaxFactsTable) -> SyntaxFactsTable:
    """Make ``table`` the current operation's table, so every resolution
    cache of the build asks the build's own backend compiler."""
    from molt.cli.cache_fingerprints import _SOURCE_TREE_FINGERPRINT_TRANSACTION

    transaction = _SOURCE_TREE_FINGERPRINT_TRANSACTION.get()
    if transaction is not None:
        transaction.syntax_facts = table
    return table


def default_syntax_facts_table() -> SyntaxFactsTable:
    """The current operation's table, else one over the backend a native dev
    build selects and the selected cache (tools and tests). It resolves both
    on its first wave, so an unused table costs nothing."""
    from molt.cli.cache_fingerprints import _SOURCE_TREE_FINGERPRINT_TRANSACTION

    transaction = _SOURCE_TREE_FINGERPRINT_TRANSACTION.get()
    if transaction is not None and isinstance(
        transaction.syntax_facts, SyntaxFactsTable
    ):
        return transaction.syntax_facts
    return SyntaxFactsTable(_default_producer)

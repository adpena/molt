"""Module-local syntax facts from the Rust compiler process (HF-938 R2, Q1).

The program plan already carries declarations for the selected revisions.
Standalone clients can request a separate wave of declarations and namespace
summaries. Those records belong to a producer, target minor, text, package
and support selection.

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
from molt.process_spawn import native_popen_application
from molt.backend_protocol import BACKEND_DAEMON_PROTOCOL_VERSION
from molt.backend_protocol_generated import (
    ImportInventory,
    ImportInventoryResult,
    InitializationImports,
    ImportInventorySource,
    ImportInventoryQuery,
    InitializationPolicy,
    IntrinsicInventoryPolicy,
    ImportInventoryRequest,
    ImportInventoryResponse,
    ImportInventoryPremise,
    ModuleNamesFacts,
    ModulePublicationsFacts,
    ModuleSyntaxFacts,
    SourceBodyRefusal,
    NamespaceSummaryFacts,
    ProgramApplicationEntries,
    ProgramCallables,
    ProgramCallableResult,
    ProgramCallableSource,
    ProgramFixedImport,
    ProgramInitializer,
    ProgramInitializerBody,
    ProgramInitializerResult,
    ProgramInitializers,
    ProgramModuleRefusal,
    ProgramFilesystemInputs,
    ProgramSourceAssessment,
    ProgramUndiagnosedSource,
    ImageObservation,
    ImageRequest,
    ImageResponse,
    LinkPrepareRequest,
    LinkPrepareResponse,
    LinkReleaseRequest,
    ProgramRevisionRequest,
    ProgramRevisionResponse,
    ProgramTexts,
    SourceKey,
    SyntaxFactsRequest,
    SyntaxFactsResponse,
    SyntaxFactsSource,
    SyntaxFactsStoreRead,
)
from molt.compiler_analysis.python_namespace_graph import (
    PythonNamespacePremise,
    SourceModuleNames,
    SourceModulePublications,
)
from molt.compiler_analysis.python_namespace_writes import (
    PythonNamespaceSummary,
    decode_python_namespace_write,
    python_package_name,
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
    from molt.cli.backend_ir_transport import BackendIrProgram
    from molt.cli.rust_cpu_policy import RustCpuPolicy
    from molt.compiler_analysis.python_source_keys import (
        PythonSourceKey,
        _PythonAstDigestAdmission,
    )


class SyntaxFactsError(RuntimeError):
    """The Rust producer could not answer a wave."""


class SyntaxFactsRefusal(SyntaxFactsError):
    """The producer answered the wave with a refusal."""


class _Response(msgspec.Struct, frozen=True, kw_only=True):
    """The daemon protocol's response envelope (hand-written until HF-994)."""

    ok: bool
    pong: bool
    held_link: bool = False
    jobs: tuple[object, ...] = ()
    error: str | None = None
    syntax_facts: SyntaxFactsResponse | None = None
    import_inventory: ImportInventoryResponse | None = None
    program_revision: ProgramRevisionResponse | None = None
    image: ImageResponse | None = None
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
    ) -> tuple[SyntaxFactsResponse, int, int]:
        response, sent, received = self._exchange("syntax_facts", request)
        if response.syntax_facts is None:
            raise SyntaxFactsError("the producer omitted its syntax facts")
        return response.syntax_facts, sent, received

    def inventory(
        self, request: ImportInventoryRequest
    ) -> tuple[ImportInventoryResponse, int, int]:
        response, sent, received = self._exchange("import_inventory", request)
        if response.import_inventory is None:
            raise SyntaxFactsError("the producer omitted its import inventory")
        return response.import_inventory, sent, received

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
        graph = response.program_revision.filesystem
        self.program_head = (
            None
            if graph is not None and response.program_revision.lowering is None
            else (request.operation, request.revision)
        )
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

    def image(self, request: ImageRequest) -> ImageResponse:
        response, _, _ = self._exchange("image", request)
        if response.image is None:
            raise SyntaxFactsError("the compiler omitted its body observations")
        return response.image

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
        | ImportInventoryRequest
        | ProgramRevisionRequest
        | ImageRequest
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
            and not isinstance(
                request, (ImageRequest, LinkPrepareRequest, LinkReleaseRequest)
            )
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
            raise SyntaxFactsRefusal(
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
    module_declaration_rows: int = 0
    round_trip_s: float = 0.0
    resent_text: int = 0
    inventory_waves: int = 0
    inventory_sources: int = 0
    inventory_resent: int = 0
    inventory_request_bytes: int = 0
    inventory_response_bytes: int = 0
    inventory_round_trip_s: float = 0.0
    program_waves: int = 0
    assessment_rounds: int = 0
    assessment_s: float = 0.0
    program_request_bytes: int = 0
    program_response_bytes: int = 0
    # Callable bodies Rust lowering refused: (module path or key, refusal row).
    source_body_refusals: list[tuple[str, SourceBodyRefusal]] = field(
        default_factory=list
    )
    # Builtin loads whose binding a writer reaches: (module, name, writer).
    builtin_refusals: list[tuple[str, str, str]] = field(default_factory=list)
    # Whole modules the Rust lowering initializes, and those it refused with
    # the first refusal. A refused module keeps its transitional lowering.
    initializers_owned: int = 0
    initializer_refusals: list[tuple[str, ProgramModuleRefusal]] = field(
        default_factory=list
    )

    def payload(self) -> dict[str, object]:
        return {
            "waves": self.waves,
            "program_waves": self.program_waves,
            "assessment_rounds": self.assessment_rounds,
            "assessment_ms": round(self.assessment_s * 1000.0, 3),
            "program_request_bytes": self.program_request_bytes,
            "program_response_bytes": self.program_response_bytes,
            "inventory_waves": self.inventory_waves,
            "inventory_sources": self.inventory_sources,
            "inventory_resent": self.inventory_resent,
            "inventory_request_bytes": self.inventory_request_bytes,
            "inventory_response_bytes": self.inventory_response_bytes,
            "inventory_round_trip_ms": round(self.inventory_round_trip_s * 1000, 3),
            "sources": self.sources,
            "store_reads": dict(sorted(self.store_reads.items())),
            "producer_ms": round(self.producer_us / 1000, 3),
            "request_bytes": self.request_bytes,
            "response_bytes": self.response_bytes,
            "module_declaration_rows": self.module_declaration_rows,
            "round_trip_ms": round(self.round_trip_s * 1000, 3),
            "resent_text": self.resent_text,
            "builtin_refusals": [
                {"module": module, "name": name, "writer": writer}
                for module, name, writer in self.builtin_refusals
            ],
            **self._source_body_refusals(),
            **self._initializer_refusals(),
        }

    def _initializer_refusals(self) -> dict[str, object]:
        by_reason: dict[str, int] = {}
        for _, refusal in self.initializer_refusals:
            for site in refusal.sites:
                if site.provenance == "root":
                    by_reason[site.reason] = by_reason.get(site.reason, 0) + 1
        return {
            "initializers_owned": self.initializers_owned,
            "initializer_refusals": [
                {
                    "module": module,
                    "reason": refusal.reason,
                    "line": refusal.line,
                    "sites": [
                        {
                            "site": source_key(site.site),
                            "reason": site.reason,
                            "provenance": site.provenance,
                            "unopened_nodes": site.unopened_nodes,
                            "origin": (
                                source_key(site.origin)
                                if site.origin is not None
                                else None
                            ),
                        }
                        for site in refusal.sites
                    ],
                }
                for module, refusal in self.initializer_refusals
            ],
            "initializer_refusals_by_reason": dict(sorted(by_reason.items())),
        }

    def _source_body_refusals(self) -> dict[str, object]:
        by_cause: dict[str, int] = {}
        by_cause_node: dict[str, dict[str, int]] = {}
        seen: set[tuple[str, SourceKey, str]] = set()
        for module, row in self.source_body_refusals:
            if row.provenance != "root":
                continue
            identity = (module, row.site or row.owner, row.cause)
            if identity in seen:
                continue
            seen.add(identity)
            by_cause[row.cause] = by_cause.get(row.cause, 0) + 1
            nodes = by_cause_node.setdefault(row.cause, {})
            node = row.node or "owner"
            nodes[node] = nodes.get(node, 0) + 1
        return {
            "source_body_refusals": [
                {
                    "module": module,
                    "owner": source_key(row.owner),
                    "cause": row.cause,
                    "node": row.node,
                    "site": source_key(row.site) if row.site is not None else None,
                    "provenance": row.provenance,
                    "unopened_nodes": row.unopened_nodes,
                    "origin": source_key(row.origin)
                    if row.origin is not None
                    else None,
                }
                for module, row in self.source_body_refusals
            ],
            "source_body_refusals_by_cause": dict(sorted(by_cause.items())),
            "source_body_refusals_by_cause_node": {
                cause: dict(sorted(nodes.items()))
                for cause, nodes in sorted(by_cause_node.items())
            },
        }


def _wire_key(key: PythonSourceKey) -> SourceKey:
    line, col, end_line, end_col, kind = key
    return SourceKey(line=line, col=col, end_line=end_line, end_col=end_col, kind=kind)


def _member_words(mask: int) -> tuple[int, ...]:
    if mask < 0 or mask.bit_length() > 192:
        raise ValueError("invalid canonical member mask")
    word = (1 << 64) - 1
    return tuple((mask >> shift) & word for shift in (0, 64, 128))


def identity_words(mask: int) -> tuple[int, ...]:
    if mask < 0 or mask.bit_length() > 256:
        raise ValueError("invalid canonical identity mask")
    word = (1 << 64) - 1
    return tuple((mask >> shift) & word for shift in (0, 64, 128, 192))


def inventory_premise(premise: PythonNamespacePremise) -> ImportInventoryPremise:
    return ImportInventoryPremise(
        foreign_writes=premise.foreign_writes,
        foreign_universe=None
        if premise.foreign_universe is None
        else tuple(sorted(premise.foreign_universe)),
        normal_none_intrinsics=identity_words(premise.normal_none_intrinsics),
        member_writes=_member_words(premise.member_writes),
        entry_member_writes=_member_words(premise.entry_member_writes),
        noncanonical_imports=premise.noncanonical_imports,
        code_rebinding=premise.code_rebinding,
        opaque_activation_sources=None
        if premise.opaque_activation_sources is None
        else tuple(map(_wire_key, premise.opaque_activation_sources)),
    )


def source_key(site: SourceKey) -> PythonSourceKey:
    return (site.line, site.col, site.end_line, site.end_col, site.kind)


def _namespace_fields(value: object) -> object:
    """Read positional cache fields in generated protocol order, including nested rows."""
    if isinstance(value, msgspec.Struct):
        value = msgspec.structs.astuple(value)
    if isinstance(value, tuple):
        return [_namespace_fields(field) for field in value]
    return value


def _decode_namespace(facts: NamespaceSummaryFacts) -> PythonNamespaceSummary:
    """Decode the Rust summary into the domain type through its one validator."""
    return PythonNamespaceSummary(
        None if facts.own_names is None else frozenset(facts.own_names),
        tuple(
            decode_python_namespace_write(_namespace_fields(row))
            for row in facts.foreign_writes
        ),
        facts.own_reflection_line,
        facts.own_namespace_line,
    )


def _decode_publications(facts: ModulePublicationsFacts) -> SourceModulePublications:
    return SourceModulePublications(
        leading_imports={row.binding: row.module for row in facts.leading_imports},
        functions={row.name: source_key(row.key) for row in facts.functions},
        qualified_calls={
            source_key(row.site): (row.binding, row.member)
            for row in facts.qualified_calls
        },
        module_getattr=facts.module_getattr,
    )


def decode_names(names: ModuleNamesFacts) -> SourceModuleNames:
    return SourceModuleNames(
        frozenset(names.universe),
        frozenset(names.initializer_bindings),
        names.isolate_spawn_line,
        tuple(
            (source_key(candidate.key), candidate.name)
            for candidate in names.callable_candidates
        ),
        names.has_star_import,
        names.needs_body_publication,
        _decode_publications(names.publications),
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
type _InventoryBatch = tuple[
    tuple[str, Path, str, PythonNamespacePremise | ImportInventoryPremise | None], ...
]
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
        self._resolved: SyntaxFactsProducer | None = None
        self._fingerprint: str | None = None
        self._wire_summaries: dict[_Slot, NamespaceSummaryFacts | None] = {}
        # Declarations belong to the text, independent of its package or slice.
        self._names: dict[
            _TextSlot, tuple[str | None, SourceModuleNames | ModuleNamesFacts | None]
        ] = {}
        self._summaries: dict[_Slot, PythonNamespaceSummary | None] = {}
        # The source's resolved from-import reads, by record.
        self._from_imports: dict[_Slot, frozenset[tuple[str, str]] | None] = {}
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
        origin, names = self._names[slot]
        if isinstance(names, ModuleNamesFacts):
            names = decode_names(names)
            self._names[slot] = origin, names
        return names if isinstance(names, SourceModuleNames) else None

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

    def from_imports(
        self,
        text: str,
        target_python: TargetPythonVersion,
        path: Path | None = None,
        *,
        utf8_file: bool = False,
        package: str | None,
    ) -> frozenset[tuple[str, str]] | None:
        """Each ``(module, member)`` a ``from module import member`` in the
        source reads. None when parsing or symbol analysis failed."""
        slot = self._record(
            text,
            target_python,
            path,
            utf8_file=utf8_file,
            package=package,
            support_roots=(),
        )
        if slot not in self._from_imports:
            # A seeded summary answered the record without a wire request.
            self._request(
                slot[0],
                [
                    self.source_request(
                        text, path if utf8_file else None, package=package
                    )
                ],
            )
        return self._from_imports[slot]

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

    def import_inventory(
        self,
        target_python: TargetPythonVersion,
        sources: _InventoryBatch,
    ) -> tuple[ImportInventory, ...]:
        """A full source audit requires a definite answer for every input."""
        from molt.stdlib_intrinsic_policy import (
            INTRINSIC_CALL_NAMES,
            LAZY_INTRINSIC_CALL_NAMES,
            STDLIB_STUB_MARKER,
        )

        policy = IntrinsicInventoryPolicy(
            loaders=tuple(sorted(INTRINSIC_CALL_NAMES | LAZY_INTRINSIC_CALL_NAMES)),
            stub_marker=STDLIB_STUB_MARKER,
        )
        answers = self._inventory(target_python, sources, policy)
        return tuple(
            answer.inventory for answer in answers if answer.inventory is not None
        )

    def initialization_imports(
        self,
        target_python: TargetPythonVersion,
        sources: _InventoryBatch,
        *,
        declarations: bool = False,
    ) -> tuple[InitializationImports | None, ...]:
        """Separate initialization dependencies from dormant client declarations.

        A refused program has no inventory. A lost result is a protocol failure.
        """
        return tuple(
            row.initialization
            for row in self._inventory(
                target_python, sources, InitializationPolicy(declarations=declarations)
            )
        )

    def _inventory(
        self,
        target_python: TargetPythonVersion,
        sources: _InventoryBatch,
        query: ImportInventoryQuery,
    ) -> tuple[ImportInventoryResult, ...]:
        """Resolve the held revisions together. Only a missing revision needs text."""
        if not sources:
            return ()
        minor = target_python.feature_version[1]

        def row(
            name: str,
            path: Path,
            text: str,
            premise: PythonNamespacePremise | ImportInventoryPremise | None,
        ) -> ImportInventorySource:
            key = self._key(text)
            package = path.name == "__init__.py"
            # Identical text can have several module names and premises.
            # The path only locates the interned tree, never the package.
            held = self._names.get((minor, key))
            return ImportInventorySource(
                source=SyntaxFactsSource(
                    key=key,
                    path=str(path) if held is None else held[0] or str(path),
                    text=text if held is None else None,
                    package=python_package_name(name, is_package=package),
                    support_roots=(),
                ),
                module_name=name,
                is_package=package,
                premise=inventory_premise(premise)
                if isinstance(premise, PythonNamespacePremise)
                else premise,
            )

        batch = ImportInventoryRequest(
            operation=self._operation,
            target_minor=minor,
            target_sys_platform=None,
            query=query,
            sources=tuple(row(*source) for source in sources),
        )
        if self._resolved is None:
            self._resolved = self._producer()
        started = time.perf_counter()
        pending = list(range(len(sources)))
        answers: dict[int, ImportInventoryResult] = {}
        with _producer_host(self._resolved) as host:
            while pending:
                response, sent, received = host.inventory(batch)
                self.stats.inventory_waves += 1
                self.stats.inventory_request_bytes += sent
                self.stats.inventory_response_bytes += received
                self._check_producer(response.producer)
                if len(response.results) != len(pending):
                    raise SyntaxFactsError("the producer skipped an inventory source")
                missing: list[int] = []
                retry: list[ImportInventorySource] = []
                for index, admitted, result in zip(
                    pending, batch.sources, response.results, strict=True
                ):
                    source = admitted.source
                    if (
                        result.key != source.key
                        or result.module_name != admitted.module_name
                    ):
                        raise SyntaxFactsError(
                            "the producer returned another source's inventory"
                        )
                    if result.refusal is not None:
                        if (
                            result.inventory is not None
                            or result.initialization is not None
                        ):
                            raise SyntaxFactsError(
                                "both refused and answered an import inventory"
                            )
                        if isinstance(query, IntrinsicInventoryPolicy):
                            raise SyntaxFactsRefusal(
                                f"{sources[index][1]}: {result.refusal.message}"
                            )
                    elif result.inventory is None and result.initialization is None:
                        if source.text is not None:
                            raise SyntaxFactsError(
                                "the producer lost an admitted inventory source"
                            )
                        missing.append(index)
                        retry.append(
                            msgspec.structs.replace(
                                admitted,
                                source=msgspec.structs.replace(
                                    source, text=sources[index][2]
                                ),
                            )
                        )
                        continue
                    elif isinstance(query, InitializationPolicy):
                        if (
                            result.inventory is not None
                            or result.initialization is None
                            or (result.initialization.declarations is not None)
                            != query.declarations
                        ):
                            raise SyntaxFactsError(
                                "the producer returned the wrong initialization scope"
                            )
                    elif (
                        result.initialization is not None
                        or result.inventory is None
                        or result.inventory.intrinsics is None
                    ):
                        raise SyntaxFactsError(
                            "the producer returned the wrong inventory scope"
                        )
                    answers[index] = result
                if missing:
                    self.stats.inventory_resent += len(missing)
                    batch = msgspec.structs.replace(batch, sources=tuple(retry))
                pending = missing
        self.stats.inventory_sources += len(sources)
        self.stats.inventory_round_trip_s += time.perf_counter() - started
        return tuple(answers[index] for index in range(len(sources)))

    def _program_step(
        self,
        target: TargetPythonVersion,
        platform: str | None,
        *,
        filesystem: ProgramFilesystemInputs | None = None,
        initializers: ProgramInitializers | None = None,
        callables: ProgramCallables | None = None,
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
            previous = (
                head[1]
                if filesystem is None and head is not None and head[0] == operation
                else None
            )
            request = ProgramRevisionRequest(
                filesystem=filesystem,
                operation=operation,
                previous=previous,
                revision=1 if previous is None else previous,
                target_minor=policy[0],
                target_sys_platform=platform,
                initializers=initializers,
                callables=callables,
                application_entries=application_entries,
            )
            response, sent, received = host.program(request)
        self.stats.program_waves += 1
        self.stats.program_request_bytes += sent
        self.stats.program_response_bytes += received
        return response

    def discover_program(
        self,
        target: TargetPythonVersion,
        platform: str | None,
        inputs: ProgramFilesystemInputs,
        assess: Callable[[ProgramUndiagnosedSource], ProgramSourceAssessment],
    ) -> ProgramRevisionResponse:
        """Hold the operation's filesystem revision. Each round the compiler
        leaves a rejected source undiagnosed, ``assess`` answers it and the
        request repeats with every answer so far."""
        from msgspec.structs import replace

        assessments: list[ProgramSourceAssessment] = []
        started: float | None = None
        while True:
            response = self._program_step(
                target,
                platform,
                filesystem=replace(inputs, assessments=tuple(assessments)),
            )
            selection = response.filesystem
            if selection is None:
                raise SyntaxFactsError("the compiler omitted the filesystem selection")
            if not selection.undiagnosed:
                if started is not None:
                    # Assessment and every repeated request after the first.
                    self.stats.assessment_s += time.perf_counter() - started
                if response.lowering is not None and response.lowering.plan is not None:
                    self.stats.builtin_refusals = [
                        (row.name, refusal.name, refusal.writer)
                        for row in response.lowering.plan.modules
                        for refusal in row.builtin_refusals
                    ]
                return response
            if started is None:
                started = time.perf_counter()
            assessments.extend(assess(row) for row in selection.undiagnosed)
            self.stats.assessment_rounds += 1

    def observe_image(
        self, project_root: Path, program: BackendIrProgram
    ) -> ImageObservation:
        """The same compiler holds symbolic bodies for this observation and the link."""
        from molt.cli.backend_execution import _write_backend_ir_lease

        if self._resolved is None:
            self._resolved = self._producer()
        request = ImageRequest(digests=program.digest_hex(), ir_path=None)
        with _producer_host(self._resolved) as host:
            reply = host.image(request)
        if reply.missing_functions:
            if reply.observation is not None:
                raise SyntaxFactsError("incomplete image has an observation")
            # Encoding can itself ask the host for an exact body. Hold no
            # producer lock while the writer runs and fence the connection.
            lease = _write_backend_ir_lease(
                project_root, program, shipped=reply.missing_functions
            )
            try:
                with _producer_host(self._resolved) as current:
                    if current is not host:
                        raise SyntaxFactsError(
                            "the image issuer changed during observation"
                        )
                    reply = current.image(
                        msgspec.structs.replace(request, ir_path=str(lease.path))
                    )
            finally:
                lease.path.unlink(missing_ok=True)
        if (
            reply.observation is None
            or reply.missing_functions
            or reply.observation.backend_ir.function_count != len(program)
        ):
            raise SyntaxFactsError("the compiler did not observe the selected program")
        return reply.observation

    def publication_store(self) -> Path:
        if self._resolved is None:
            self._resolved = self._producer()
        if self._resolved.store is None:
            raise SyntaxFactsError("source publication requires an issuer body store")
        return self._resolved.store.resolve()

    def publish_application_entries(
        self,
        target: TargetPythonVersion,
        platform: str | None,
        plan: ProgramApplicationEntries,
    ) -> tuple[Path, tuple[ProgramInitializerBody, ...], ProgramTexts]:
        from msgspec.structs import replace

        store = self.publication_store()
        response = self._program_step(
            target, platform, application_entries=replace(plan, store=str(store))
        )
        if response.application_entries is None or response.texts is None:
            raise SyntaxFactsError(
                "the compiler omitted its synthetic application bodies"
            )
        return store, response.application_entries, response.texts

    def source_request(
        self,
        text: str,
        path: Path | None,
        *,
        package: str | None,
        support_roots: tuple[str, ...] = (),
    ) -> SyntaxFactsSource:
        """Describe captured text or the UTF-8 file that holds its generation.
        A top-level module's empty ``__package__`` travels as no package."""
        return SyntaxFactsSource(
            key=self._key(text),
            path=None if path is None else str(path),
            text=text if path is None else None,
            package=package or None,
            support_roots=support_roots,
        )

    def publish_initializers(
        self,
        target: TargetPythonVersion,
        platform: str | None,
        modules: tuple[ProgramInitializer, ...],
        *,
        fixed_imports: tuple[ProgramFixedImport, ...],
        hold_for_link: bool = False,
        materialize: str | None = None,
    ) -> tuple[Path, tuple[ProgramInitializerResult, ...]] | None:
        if self._resolved is None:
            self._resolved = self._producer()
        store = self._resolved.store
        if store is None:
            return None
        store = store.resolve()
        if not modules:
            return store, ()
        published = self._program_step(
            target,
            platform,
            initializers=ProgramInitializers(
                fixed_imports=fixed_imports,
                store=str(store),
                modules=modules,
                hold_for_link=hold_for_link,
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
            ):
                raise SyntaxFactsError(
                    "the compiler published an unrelated initializer"
                )
            if row.refusal is not None and row.bodies:
                raise SyntaxFactsError("a refused initializer published bodies")
            seen.add(module)
            if materialize is None:
                if row.refusal is None:
                    self.stats.initializers_owned += 1
                else:
                    self.stats.initializer_refusals.append((module, row.refusal))
        return store, published

    def publish_callables(
        self,
        target: TargetPythonVersion,
        platform: str | None,
        modules: tuple[ProgramCallableSource, ...],
        fixed_imports: tuple[ProgramFixedImport, ...],
        store: Path,
    ) -> tuple[ProgramCallableResult, ...]:
        if not modules:
            return ()
        rows = self._program_step(
            target,
            platform,
            callables=ProgramCallables(
                modules=modules,
                store=str(store),
                fixed_imports=fixed_imports,
            ),
        ).callables
        if len(rows) != len(modules):
            raise SyntaxFactsError("incomplete source callable response")
        for request, row in zip(modules, rows, strict=True):
            source = request.source
            if (
                request.context.module != row.module
                or source.key != row.source_key
                or row.record is not None
                and row.record.source_key != source.key
            ):
                raise SyntaxFactsError("unrelated source callable response")
            self.stats.source_body_refusals.extend(
                (source.path or source.key, refusal) for refusal in row.refusals
            )
        return rows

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

    def _check_producer(self, producer: str) -> None:
        if self._fingerprint is None:
            self._fingerprint = producer
        elif self._fingerprint != producer:
            raise SyntaxFactsError(
                "the syntax facts producer changed within an operation"
            )

    def _request(
        self, minor: int, sources: list[SyntaxFactsSource]
    ) -> list[ModuleSyntaxFacts | None]:
        if self._resolved is None:
            self._resolved = self._producer()
        producer = self._resolved
        started = time.perf_counter()
        with _producer_host(producer) as host:
            response, sent, received = host.request(
                SyntaxFactsRequest(
                    operation=self._operation,
                    target_minor=minor,
                    store=None if producer.store is None else str(producer.store),
                    sources=tuple(sources),
                )
            )
        self.stats.round_trip_s += time.perf_counter() - started
        self._check_producer(response.producer)
        self.stats.request_bytes += sent
        self.stats.response_bytes += received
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
                self._from_imports.setdefault(
                    slot,
                    None
                    if facts.from_imports is None
                    else frozenset(
                        (row.module, row.member) for row in facts.from_imports
                    ),
                )
                text_slot = (minor, source.key)
                self._names.setdefault(text_slot, (source.path, facts.names))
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
    json_output: bool = False,
    warnings: list[str] | None = None,
) -> SyntaxFactsTable:
    """The table of one build: the exact backend compiler the build selects
    (so discovery admits no second variant) and the build's cache."""
    from molt.cli.backend_compile import (
        _prepare_compiler_process,
        _ensure_selected_backend_binary,
        _select_backend_binary,
    )
    from molt.cli.backend_execution import (
        _backend_environment_with_compiler_fingerprint,
        resident_backend_daemon,
    )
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
        daemon = None
        if daemon_target_triple is not None:
            environment = _backend_environment_with_compiler_fingerprint(
                os.environ, result.cache_compiler_fingerprint
            )
            environment.pop("MOLT_EMISSION_SCOPE", None)
            dispatch, failure = _prepare_compiler_process(
                molt_root=molt_root,
                backend_cargo_profile=selection.cargo_profile,
                backend_env=environment,
                backend_bin=result.binary,
                backend_binary_observation=result.binary_observation,
                target_triple=daemon_target_triple,
                backend_features=selection.features,
                start_daemon=True,
                backend_daemon_config_digest=None,
                phase_starts=None,
                json_output=json_output,
                warnings=warnings if warnings is not None else [],
            )
            if failure is not None or dispatch is None:
                raise SyntaxFactsError("could not acquire the source compiler")
            if dispatch.daemon_ready:
                assert dispatch.daemon_socket is not None
                assert dispatch.backend_daemon_config_digest is not None
                daemon = resident_backend_daemon(
                    project_root=molt_root,
                    cargo_profile=selection.cargo_profile,
                    backend_bin=result.binary,
                    config_digest=dispatch.backend_daemon_config_digest,
                    socket_path=dispatch.daemon_socket,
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

"""Module-local syntax facts from the Rust compiler process (HF-938 R2).

Discovery asks the backend binary (``molt-backend --stdio``) for each
source's namespace declarations: the universe of names its code can spell,
its initializer bindings, its isolate spawn line and its flat callable
declarations. One request carries one discovery wave: every source the
operation expects and has not described yet. The Rust side parses each new
source once, in parallel, and keeps a content-addressed record per producer,
target minor and text, so a warm build reads records without parsing.

The child speaks the daemon protocol (one JSON line each way;
``runtime/backend_protocol.toml``) and exits when its stdin closes, so it
never outlives the operation that started it.
"""

from __future__ import annotations

import hashlib
import os
import subprocess
import tempfile
import time
from collections.abc import Callable
from dataclasses import dataclass, field
from pathlib import Path
from typing import TYPE_CHECKING

import msgspec

from molt.backend_protocol import BACKEND_DAEMON_PROTOCOL_VERSION
from molt.backend_protocol_generated import (
    ModuleNamesFacts,
    ModuleSyntaxFacts,
    SyntaxFactsRequest,
    SyntaxFactsResponse,
    SyntaxFactsSource,
    SyntaxFactsStoreRead,
)
from molt.compiler_analysis.python_namespace_graph import SourceModuleNames
from molt.target_python import TargetPythonVersion
from molt.typed_cache import typed_cache

if TYPE_CHECKING:
    from molt.backend_executable_names import CodegenBackend
    from molt.cli.rust_cpu_policy import RustCpuPolicy


class SyntaxFactsError(RuntimeError):
    """The Rust producer could not answer a wave."""


class _Response(msgspec.Struct, frozen=True, kw_only=True):
    """The daemon protocol's response envelope (hand-written until HF-988)."""

    ok: bool
    pong: bool
    jobs: tuple[object, ...] = ()
    error: str | None = None
    syntax_facts: SyntaxFactsResponse | None = None


_ENCODER = msgspec.json.Encoder()
_RESPONSE = msgspec.json.Decoder(_Response)


class _StdioHost:
    """One ``molt-backend --stdio`` child: a request line in, a response line out."""

    def __init__(self, binary: Path) -> None:
        # A file, not a pipe: the child's diagnostics can never fill a buffer
        # this process is not reading.
        self._stderr = tempfile.TemporaryFile()
        self._process = subprocess.Popen(
            [str(binary), "--stdio"],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=self._stderr,
        )

    def request(self, request: SyntaxFactsRequest) -> SyntaxFactsResponse:
        process = self._process
        assert process.stdin is not None and process.stdout is not None
        line = _ENCODER.encode(
            {"version": BACKEND_DAEMON_PROTOCOL_VERSION, "syntax_facts": request}
        )
        try:
            process.stdin.write(line + b"\n")
            process.stdin.flush()
            raw = process.stdout.readline()
        except OSError as exc:
            raise SyntaxFactsError(f"the syntax facts producer failed: {exc}") from exc
        if not raw:
            process.wait()
            self._stderr.seek(0)
            stderr = self._stderr.read()
            raise SyntaxFactsError(
                "the syntax facts producer exited: "
                + stderr.decode("utf-8", "replace").strip()
            )
        response = _RESPONSE.decode(raw)
        if not response.ok or response.syntax_facts is None:
            raise SyntaxFactsError(
                f"the syntax facts producer refused the wave: {response.error}"
            )
        return response.syntax_facts

    def close(self) -> None:
        process = self._process
        if process.stdin is not None:
            process.stdin.close()
        try:
            process.wait(timeout=10)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()
        self._stderr.close()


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
    round_trip_s: float = 0.0
    resent_text: int = 0

    def payload(self) -> dict[str, object]:
        return {
            "waves": self.waves,
            "sources": self.sources,
            "store_reads": dict(sorted(self.store_reads.items())),
            "producer_ms": round(self.producer_us / 1000, 3),
            "round_trip_ms": round(self.round_trip_s * 1000, 3),
            "resent_text": self.resent_text,
        }


def _decode_names(names: ModuleNamesFacts) -> SourceModuleNames:
    return SourceModuleNames(
        frozenset(names.universe),
        frozenset(names.initializer_bindings),
        names.isolate_spawn_line,
        tuple(
            (
                (
                    candidate.key.line,
                    candidate.key.col,
                    candidate.key.end_line,
                    candidate.key.end_col,
                    candidate.key.kind,
                ),
                candidate.name,
            )
            for candidate in names.callable_candidates
        ),
    )


@dataclass(frozen=True, slots=True)
class SyntaxFactsProducer:
    """The backend compiler that answers and the record root it keeps."""

    binary: Path
    store: Path | None


@dataclass(frozen=True, slots=True)
class _Pending:
    key: str
    text: str
    path: Path | None
    utf8_file: bool


type _Slot = tuple[int, str]


class SyntaxFactsTable:
    """The operation's syntax facts, by target minor and text key, fetched
    one wave at a time.

    ``producer`` resolves the backend compiler and the content-addressed
    record root (``None`` keeps no records) once, on the first wave.
    """

    def __init__(self, producer: Callable[[], SyntaxFactsProducer]) -> None:
        self._producer = producer
        self._store: Path | None = None
        self._host: _StdioHost | None = None
        self._facts: dict[_Slot, ModuleSyntaxFacts] = {}
        # One decoded value per source: premises built from a universe keep
        # this one frozenset (identity makes their equality checks cheap and
        # their memory shared), never a fresh copy per caller.
        self._names: dict[_Slot, SourceModuleNames | None] = {}
        self._keys: dict[str, str] = {}
        self._pending: dict[int, dict[str, _Pending]] = {}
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
    ) -> None:
        """Add a source to the next wave. ``utf8_file`` says ``path`` holds
        UTF-8 bytes that decode to ``text``; otherwise the text is sent."""
        minor = target_python.feature_version[1]
        key = self._key(text)
        pending = self._pending.setdefault(minor, {})
        if (minor, key) not in self._facts and key not in pending:
            pending[key] = _Pending(key, text, path, utf8_file)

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
        if slot in self._names:
            return self._names[slot]
        facts = self._facts.get(slot)
        if facts is None:
            self.expect(text, target_python, path, utf8_file=utf8_file)
            self.flush()
            facts = self._facts[slot]
        decoded = None if facts.names is None else _decode_names(facts.names)
        self._names[slot] = decoded
        return decoded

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
            answered = self._request(
                minor,
                [
                    SyntaxFactsSource(
                        key=item.key,
                        path=str(item.path) if item.utf8_file and item.path else None,
                        text=None if item.utf8_file and item.path else item.text,
                    )
                    for item in pending
                ],
            )
            # A file whose text changed since the caller read it is described
            # from the caller's text, which is what the build compiles.
            changed = [item for item, facts in zip(pending, answered) if facts is None]
            if changed:
                self.stats.resent_text += len(changed)
                self._request(
                    minor,
                    [
                        SyntaxFactsSource(key=item.key, path=None, text=item.text)
                        for item in changed
                    ],
                )

    def start(self) -> None:
        """Resolve the producer and start its child now.

        A build calls this before discovery: admitting the backend compiler
        allocates transiently, and done first that memory is reused by
        discovery instead of adding to its peak.
        """
        if self._host is None:
            producer = self._producer()
            self._store = producer.store
            self._host = _StdioHost(producer.binary)

    def _request(
        self, minor: int, sources: list[SyntaxFactsSource]
    ) -> list[ModuleSyntaxFacts | None]:
        self.start()
        assert self._host is not None
        started = time.perf_counter()
        response = self._host.request(
            SyntaxFactsRequest(
                target_minor=minor,
                store=None if self._store is None else str(self._store),
                sources=tuple(sources),
            )
        )
        self.stats.round_trip_s += time.perf_counter() - started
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
                if result.facts.key != source.key:
                    raise SyntaxFactsError(
                        "the syntax facts producer answered another source"
                    )
                self._facts[minor, source.key] = result.facts
            out.append(result.facts)
        return out

    def close(self) -> None:
        if self._host is not None:
            self._host.close()
            self._host = None


def build_syntax_facts_table(
    *,
    molt_root: Path,
    backend_cargo_profile: str,
    is_wasm: bool,
    codegen_backend: CodegenBackend,
    rust_cpu: RustCpuPolicy,
    cargo_timeout: float | None,
    cache_root: Path,
) -> SyntaxFactsTable:
    """The table of one build: the exact backend compiler the build selects
    (so discovery admits no second variant) and the build's cache."""
    from molt.cli.backend_compile import (
        _ensure_selected_backend_binary,
        _select_backend_binary,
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
        return SyntaxFactsProducer(result.binary, syntax_facts_store_root(cache_root))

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

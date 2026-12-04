"""Admit binary companions of existing syntax records on cold lowering only."""

from __future__ import annotations

import contextlib
import hashlib
import re
from collections.abc import Callable
from dataclasses import dataclass
from pathlib import Path
from typing import TYPE_CHECKING, Any

import msgspec

from molt.backend_protocol_generated import (
    ProgramInitializer,
    ProgramInitializerBody,
    ProgramInitializerContext,
    ProgramInitializerMode,
    ProgramInitializerResult,
    StoredSourceBody,
)
from molt.cli.function_records import (
    FunctionWireSeed,
    function_body_digest,
    published_operations,
    read_published_function,
)
from molt.cli.module_source import _ModuleSourceLease
from molt.compiled_symbols import module_function_prefix, module_init_symbol
from molt.file_publication import PublicationDurability, atomic_write_bytes
from molt.frontend._types import _MOLT_CLOSURE_PARAM
from molt.frontend.module_publication import FunctionAssemblyMetadata
from molt.source_callable_bodies import (
    PublishedSourceFunction,
    SourceAssemblyFacts,
    SourceCallableBodies,
    SourceInitializerFacts,
    SourceModuleBodyFacts,
    decode_source_callable_record,
)

if TYPE_CHECKING:
    from molt.cli.frontend_pipeline import _PreparedFrontendPipelineBundle
    from molt.cli.module_registry import ModuleRegistry
    from molt.target_python import TargetPythonVersion

_DIGEST = re.compile(r"[0-9a-f]{64}")


class SourceBodyPublicationError(ValueError):
    """An advertised callable companion could not be admitted."""


@dataclass(frozen=True, slots=True)
class SourceBodyPublication:
    store: Path
    producer_fingerprint: str
    record: StoredSourceBody
    source_sha256: str
    source_path: Path

    def read(
        self,
        source: _ModuleSourceLease,
        target_minor: int,
    ) -> SourceCallableBodies:
        if (
            source.source_sha256 != self.source_sha256
            or source.path != self.source_path
            or _DIGEST.fullmatch(self.record.digest) is None
            or self.record.size <= 0
        ):
            raise SourceBodyPublicationError("invalid advertised source-body identity")
        digest = self.record.digest
        path = self.store / "callable-bodies" / digest[:2] / f"{digest}.msgpack"
        try:
            with path.open("rb") as lease:
                encoded = lease.read(self.record.size + 1)
            if (
                len(encoded) != self.record.size
                or hashlib.sha256(encoded).hexdigest() != digest
            ):
                raise ValueError(
                    "source-body bytes differ from advertised digest or size"
                )
            return decode_source_callable_record(
                encoded, source_key=self.record.source_key, target_minor=target_minor
            )
        except (OSError, ValueError, OverflowError, msgspec.DecodeError) as error:
            # An immutable digest can be regenerated without removing a fact
            # or racing another writer's replacement of the published bytes.
            with contextlib.suppress(OSError):
                atomic_write_bytes(
                    path.with_suffix(".repair"),
                    b"",
                    durability=PublicationDurability.RECONSTRUCTIBLE,
                    purpose="source-body-repair",
                )
            raise SourceBodyPublicationError(str(error)) from error


def _read_initializer_body(store: Path, digest: str, size: int) -> bytes:
    if size <= 0:
        raise ValueError("initializer body size must be positive")
    path = store / "module-bodies" / digest[:2] / f"{digest}.msgpack"
    with path.open("rb") as handle:
        encoded = handle.read(size + 1)
    if len(encoded) != size or function_body_digest(encoded).hex() != digest:
        raise ValueError("module initializer bytes differ from receipt")
    return encoded


def _read_module_body(
    store: Path,
    record: ProgramInitializerBody,
    facts: SourceAssemblyFacts,
    header: dict[str, Any] | None,
    materialize: Callable[[str], bytes] | None,
) -> FunctionWireSeed:
    if (
        not facts.kinds
        or facts.op_count <= 0
        or _DIGEST.fullmatch(record.digest) is None
    ):
        raise ValueError("module body has no verified assembly facts")
    digest = bytes.fromhex(record.digest)
    if record.wire_size is not None:
        encoded = _read_initializer_body(store, record.digest, record.wire_size)
        return FunctionWireSeed(
            read_published_function(encoded, facts), digest, encoded=encoded
        )
    if header is None or header.pop("ops", None) != [] or materialize is None:
        raise ValueError("held module body has no header or materializer")
    materialized: bytes | None = None

    def load() -> bytes:
        nonlocal materialized
        if materialized is None:
            materialized = materialize(record.digest)
        return materialized

    function = PublishedSourceFunction(
        header, lambda: published_operations(load()), facts
    )
    return FunctionWireSeed(function, digest, encoded=load)


def read_module_initializer(
    store: Path,
    request: ProgramInitializer,
    record: ProgramInitializerResult,
    source: _ModuleSourceLease,
    *,
    target_minor: int,
    platform: str | None,
    materialize: Callable[[str], bytes] | None = None,
) -> dict[str, Any]:
    """Admit the Rust issuer's complete ordered module and declared bodies."""
    context = request.context
    receipt = record.publication
    if (
        receipt.source_key != request.source.key
        or receipt.context != context
        or receipt.target_minor != target_minor
        or receipt.target_sys_platform != platform
        or not record.bodies
    ):
        raise SourceBodyPublicationError(
            "module initializer receipt names a different source or execution"
        )
    seeds: list[FunctionWireSeed] = []
    code_ids: dict[str, int] = {}
    function_names: set[str] = set()
    metadata: dict[str, FunctionAssemblyMetadata] = {}
    operation_count = 0
    try:
        head, *declarations = record.bodies
        initializer, header = msgspec.msgpack.decode(
            bytes.fromhex(head.assembly),
            type=tuple[SourceInitializerFacts, dict[str, Any] | None],
        )
        seed = _read_module_body(store, head, initializer, header, materialize)
        function = seed.function
        if (
            function.get("name") != context.symbol
            or function.get("module") != context.module
            or function.get("source_file") != context.filename
            or function.get("params") != []
            or function.get("return_abi") != "void"
            or not 0
            <= initializer.initializer.module_object_index
            < initializer.op_count
        ):
            raise ValueError("module initializer has no executable owner")
        seeds.append(seed)
        function_names.add(context.symbol)
        for _, kind, _, symbol in initializer.string_operands:
            if kind == "code_slot_set":
                code_ids.setdefault(symbol, len(code_ids))
        operation_count += initializer.op_count
        for body in declarations:
            facts, header = msgspec.msgpack.decode(
                bytes.fromhex(body.assembly),
                type=tuple[SourceModuleBodyFacts, dict[str, Any] | None],
            )
            seed = _read_module_body(store, body, facts, header, materialize)
            function = seed.function
            name = function.get("name")
            if (
                not isinstance(name, str)
                or not name.startswith(context.function_prefix)
                or name in function_names
                or name not in code_ids
                or function.get("module") != context.module
                or function.get("source_file") != context.filename
            ):
                raise ValueError("module declaration has no executable owner")
            declaration = initializer.initializer.declarations.get(name)
            if declaration is None:
                raise ValueError("module declaration lost its exact signature")
            signature = declaration.signature
            positional = signature["positional"]
            keyword_only = signature["keyword_only"]
            posonly = signature["positional_only"]
            transport_params = [_MOLT_CLOSURE_PARAM] if declaration.class_cell else []
            transport_params.extend(positional)
            transport_params.extend(keyword_only)
            if (
                not 0 <= posonly <= len(positional)
                or signature["var_positional"]
                or signature["var_keyword"]
                or function.get("params") != transport_params
            ):
                raise ValueError("module declaration lost its supported call shape")
            metadata[name] = {
                "source_callable_body": True,
                "callable_declaration": {
                    "execution_kind": "sync",
                    "positional_only": positional[:posonly],
                    "positional_or_keyword": positional[posonly:],
                    "keyword_only": keyword_only,
                    "vararg": None,
                    "varkw": None,
                    "positional_default_count": signature["positional_defaults"],
                    "keyword_defaults": signature["keyword_only_defaults"],
                    "freevars": ["__class__"] if declaration.class_cell else [],
                    "cellvars": [],
                },
            }
            function_names.add(name)
            seeds.append(seed)
            operation_count += facts.op_count
        if (
            context.symbol not in code_ids
            or initializer.initializer.declarations.keys() != metadata.keys()
            or len({seed.digest for seed in seeds}) != len(seeds)
        ):
            raise ValueError("module body set lost its exact code ownership")
    except (OSError, ValueError, OverflowError, msgspec.DecodeError) as error:
        raise SourceBodyPublicationError(str(error)) from error
    if context.mode != "imported":
        # Entry ownership currently admits only literal source. Its host
        # export contract has one holder and no live callable to export.
        metadata[context.symbol] = {"app_callable_bindings": []}
    return {
        "source_sha256": source.source_sha256,
        "functions": [seed.function for seed in seeds],
        "function_digest_seeds": tuple(seeds),
        "func_code_ids": code_ids,
        "local_classes": {},
        # Admitted modules have no static native injection; the exact emitted
        # bodies already own the frame and exception operations.
        "function_metadata": metadata,
        "source_lowering_counts": {
            "rust_modules": 1,
            "rust_module_initializers": 1,
            "rust_bodies": len(seeds),
            "rust_ops": operation_count,
            "rust_initializer_source_reparses": int(record.source_parsed),
        },
    }


def publish_module_initializers(
    frontend: _PreparedFrontendPipelineBundle,
    registry: ModuleRegistry | None,
    entry_module: str,
    target_python: TargetPythonVersion,
    *,
    hold_for_link: bool = False,
) -> dict[str, dict[str, Any]]:
    """Collect complete initializers before offering modules to Python workers."""
    table = frontend.syntax_facts
    catalog = frontend.module_source_catalog
    if table is None or registry is None or not catalog.initializer_sources:
        return {}
    execution = frontend.prepared_frontend_run_ticket.frontend_layer_execution_context
    metadata = execution.module_graph_metadata
    native_modules = {
        spec.module for spec in frontend.native_artifact_plan.native_module_init_specs()
    }
    candidates: dict[str, ProgramInitializer] = {}
    for module in frontend.module_order:
        row = registry.row_of(module)
        source = catalog.initializer_sources.get(module)
        if row is None or source is None or module in native_modules:
            continue
        filename = metadata.logical_source_path_by_module[module]
        mode: ProgramInitializerMode
        if module != entry_module:
            mode = "imported"
        elif "multiprocessing.spawn" in execution.known_modules:
            if metadata.module_execution_kind_by_module[module] == "script":
                # Script metadata and a spawn-guarded alias must be kept
                # together when this invocation form moves.
                continue
            mode = "main_unless_spawning"
        elif metadata.module_execution_kind_by_module[module] == "script":
            mode = "script"
        else:
            mode = "main"
        candidates[module] = ProgramInitializer(
            source=source,
            context=ProgramInitializerContext(
                module=module,
                symbol=module_init_symbol(module),
                function_prefix=module_function_prefix(module),
                filename=filename,
                mode=mode,
                package_directory=(
                    Path(filename).parent.as_posix()
                    if metadata.module_is_package_by_module[module]
                    else None
                ),
                global_layout=row.globals,
            ),
        )
    published = table.publish_initializers(
        target_python,
        execution.target_sys_platform,
        tuple(candidates.values()),
        hold_for_link=hold_for_link,
    )
    if published is None:
        return {}
    store, records = published

    def admit(record: ProgramInitializerResult) -> dict[str, Any]:
        module = record.publication.context.module
        candidate = candidates[module]

        def materialize(digest: str) -> bytes:
            answer = table.publish_initializers(
                target_python,
                execution.target_sys_platform,
                (candidate,),
                materialize=digest,
            )
            if answer is None:
                raise SourceBodyPublicationError("held initializer lost its compiler")
            owned_store, rows = answer
            if len(rows) != 1:
                raise SourceBodyPublicationError("held initializer lost its source")
            row = rows[0]
            if (
                owned_store != store
                or row.publication != record.publication
                or len(row.bodies) != 1
            ):
                raise SourceBodyPublicationError("held initializer lost its exact body")
            body = row.bodies[0]
            if body.digest != digest or body.wire_size is None:
                raise SourceBodyPublicationError("held initializer lost its exact body")
            try:
                return _read_initializer_body(store, digest, body.wire_size)
            except (OSError, ValueError, OverflowError) as error:
                raise SourceBodyPublicationError(str(error)) from error

        return read_module_initializer(
            store,
            candidate,
            record,
            catalog.leases[module],
            target_minor=target_python.feature_version[1],
            platform=execution.target_sys_platform,
            materialize=materialize if hold_for_link else None,
        )

    return {record.publication.context.module: admit(record) for record in records}

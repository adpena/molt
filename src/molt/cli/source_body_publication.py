"""Admit binary companions of existing syntax records on cold lowering only."""

from __future__ import annotations

import contextlib
import hashlib
import re
from dataclasses import dataclass
from pathlib import Path
from typing import TYPE_CHECKING, Any

import msgspec

from molt.backend_protocol_generated import (
    ProgramInitializer,
    ProgramInitializerContext,
    ProgramInitializerMode,
    ProgramInitializerReceipt,
    ProgramInitializerResult,
    StoredSourceBody,
)
from molt.cli.function_records import (
    FunctionWireSeed,
    function_body_digest,
    read_published_function,
)
from molt.compiled_symbols import module_init_symbol
from molt.cli.module_source import _ModuleSourceLease
from molt.file_publication import PublicationDurability, atomic_write_bytes
from molt.source_callable_bodies import (
    SourceCallableBodies,
    SourceInitializerFacts,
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


def read_module_initializer(
    store: Path,
    request: ProgramInitializer,
    record: ProgramInitializerResult,
    source: _ModuleSourceLease,
    *,
    target_minor: int,
    platform: str | None,
) -> dict[str, Any]:
    """Admit the Rust issuer receipt above its already validated body."""
    context = request.context
    if (
        record.module != context.module
        or record.source_key != request.source.key
        or _DIGEST.fullmatch(record.receipt) is None
    ):
        raise SourceBodyPublicationError("invalid advertised module initializer")
    directory = store / "module-initializers" / record.receipt[:2]
    try:
        metadata = (directory / f"{record.receipt}.msgpack").read_bytes()
        if hashlib.sha256(metadata).hexdigest() != record.receipt:
            raise ValueError(
                "module initializer receipt differs from advertised digest"
            )
        receipt, facts = msgspec.msgpack.decode(
            metadata, type=tuple[ProgramInitializerReceipt, SourceInitializerFacts]
        )
        if (
            receipt.source_key != request.source.key
            or receipt.context != context
            or receipt.target_minor != target_minor
            or receipt.target_sys_platform != platform
            or _DIGEST.fullmatch(receipt.digest) is None
            or receipt.size <= 0
        ):
            raise ValueError(
                "module initializer receipt names a different source or execution"
            )
        digest = bytes.fromhex(receipt.digest)
        path = (
            store / "module-bodies" / receipt.digest[:2] / f"{receipt.digest}.msgpack"
        )
        with path.open("rb") as handle:
            encoded = handle.read(receipt.size + 1)
        if len(encoded) != receipt.size or function_body_digest(encoded) != digest:
            raise ValueError("module initializer bytes differ from receipt")
        function = read_published_function(encoded, facts)
        if (
            function.get("name") != context.symbol
            or function.get("module") != context.module
            or function.get("source_file") != context.filename
            or function.get("params") != []
            or function.get("return_abi") != "void"
            or not 0 <= facts.initializer.module_object_index < facts.op_count
        ):
            raise ValueError("module initializer has no executable owner")
    except (OSError, ValueError, OverflowError, msgspec.DecodeError) as error:
        raise SourceBodyPublicationError(str(error)) from error
    return {
        "source_sha256": source.source_sha256,
        "functions": [function],
        "function_digest_seeds": (FunctionWireSeed(function, digest, encoded=encoded),),
        "func_code_ids": {context.symbol: 0},
        "local_classes": {},
        # This route excludes modules that consume the static-native injection
        # boundary. The executable owns its frame and exception operations.
        "function_metadata": {},
        "source_lowering_counts": {
            "rust_modules": 1,
            "rust_module_initializers": 1,
            "rust_bodies": 1,
            "rust_ops": facts.op_count,
            "rust_initializer_source_reparses": int(record.source_parsed),
        },
    }


def publish_literal_module_initializers(
    frontend: _PreparedFrontendPipelineBundle,
    registry: ModuleRegistry | None,
    entry_module: str,
    target_python: TargetPythonVersion,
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
        target_python, execution.target_sys_platform, tuple(candidates.values())
    )
    if published is None:
        return {}
    store, records = published
    return {
        record.module: read_module_initializer(
            store,
            candidates[record.module],
            record,
            catalog.leases[record.module],
            target_minor=target_python.feature_version[1],
            platform=execution.target_sys_platform,
        )
        for record in records
    }

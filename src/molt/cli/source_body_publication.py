"""Publish complete initializers and the remaining ordinary source bodies."""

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
    ProgramApplicationEntries,
    ProgramCallableSource,
    ProgramFixedImport,
    ProgramImportHook,
    ProgramInitializer,
    ProgramInitializerBody,
    ProgramInitializerCallableSupply,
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
    *,
    retained: bool = False,
) -> FunctionWireSeed:
    if (
        not facts.kinds
        or facts.op_count <= 0
        or _DIGEST.fullmatch(record.digest) is None
    ):
        raise ValueError("module body has no verified assembly facts")
    digest = bytes.fromhex(record.digest)
    size = record.wire_size
    if size is not None and not retained:
        encoded = _read_initializer_body(store, record.digest, size)
        return FunctionWireSeed(
            read_published_function(encoded, facts), digest, encoded=encoded
        )
    if (
        header is None
        or header.pop("ops", None) != []
        or (size is None and materialize is None)
    ):
        raise ValueError("held module body has no header or materializer")
    materialized: bytes | None = None

    def load() -> bytes:
        nonlocal materialized
        if materialized is None:
            if size is None:
                assert materialize is not None
                materialized = materialize(record.digest)
            else:
                materialized = _read_initializer_body(store, record.digest, size)
        return materialized

    function = PublishedSourceFunction(
        header, lambda: published_operations(load()), facts
    )
    return FunctionWireSeed(function, digest, encoded=load)


def read_application_entries(
    store: Path,
    plan: ProgramApplicationEntries,
    records: tuple[ProgramInitializerBody, ...],
) -> tuple[FunctionWireSeed, ...]:
    expected = [
        ("molt_host_init", None, "void", []),
        ("molt_main", None, "void", []),
        ("molt_isolate_bootstrap", None, "value", []),
    ]
    if plan.trampoline_target is not None:
        expected.insert(0, (plan.entry_symbol, "__main__", "void", []))
    if plan.source_imports is not None:
        expected.append(("molt_isolate_import", None, "value", ["p0"]))
    try:
        seeds = []
        for body, (name, module, abi, params) in zip(records, expected, strict=True):
            facts, header = msgspec.msgpack.decode(
                bytes.fromhex(body.assembly),
                type=tuple[SourceAssemblyFacts, dict[str, Any] | None],
            )
            if (
                body.wire_size is None
                or body.wire_size <= 0
                or (header is not None) != plan.hold_for_link
            ):
                raise ValueError("synthetic application body has invalid lease custody")
            seed = _read_module_body(
                store, body, facts, header, None, retained=plan.hold_for_link
            )
            function = seed.function
            if (
                function.get("name") != name
                or function.get("module") != module
                or function.get("return_abi") != abi
                or function.get("params") != params
                or function.get("is_extern", False)
            ):
                raise ValueError(
                    "synthetic application body has a different owner or ABI"
                )
            seeds.append(seed)
        return tuple(seeds)
    except (OSError, ValueError, msgspec.DecodeError) as error:
        raise SourceBodyPublicationError(str(error)) from error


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
    rust_operations = 0
    python_operations = 0
    python_bodies = 0

    def record_code_slots(facts: SourceAssemblyFacts) -> None:
        for _, kind, _, symbol in facts.string_operands:
            if kind == "code_slot_set":
                code_ids.setdefault(symbol, len(code_ids))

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
        record_code_slots(initializer)
        rust_operations += initializer.op_count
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
            transport = function.get("params")
            if declaration.execution_kind == "sync":
                transport_params = (
                    [_MOLT_CLOSURE_PARAM] if declaration.class_cell else []
                )
                transport_params.extend(positional)
                if declaration.vararg is not None:
                    transport_params.append(declaration.vararg)
                transport_params.extend(keyword_only)
                if declaration.varkw is not None:
                    transport_params.append(declaration.varkw)
                valid_transport = transport == transport_params
            else:
                valid_transport = transport == ["self"]
            if (
                not valid_transport
                or bool(declaration.vararg) != signature["var_positional"]
                or bool(declaration.varkw) != signature["var_keyword"]
                or not 0 <= posonly <= len(positional)
            ):
                raise ValueError("module declaration lost its supported call shape")
            metadata[name] = {
                "source_callable_body": True,
                "callable_declaration": {
                    "execution_kind": declaration.execution_kind,
                    "positional_only": positional[:posonly],
                    "positional_or_keyword": positional[posonly:],
                    "keyword_only": keyword_only,
                    "vararg": declaration.vararg,
                    "varkw": declaration.varkw,
                    "positional_default_count": signature["positional_defaults"],
                    "keyword_defaults": signature["keyword_only_defaults"],
                    "freevars": ["__class__"] if declaration.class_cell else [],
                    "cellvars": [],
                },
            }
            function_names.add(name)
            seeds.append(seed)
            record_code_slots(facts)
            if declaration.python_body:
                python_bodies += 1
                python_operations += facts.op_count
            else:
                rust_operations += facts.op_count
        if (
            not function_names.issubset(code_ids)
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
    counts = {
        "rust_modules": 1,
        "rust_module_initializers": 1,
        "rust_bodies": len(seeds) - python_bodies,
        "rust_ops": rust_operations,
        "rust_initializer_source_reparses": int(record.source_parsed),
    }
    if python_bodies:
        counts.update(python_bodies=python_bodies, python_ops=python_operations)
    return {
        "source_sha256": source.source_sha256,
        "functions": [seed.function for seed in seeds],
        "function_digest_seeds": tuple(seeds),
        "func_code_ids": code_ids,
        "local_classes": {},
        # Admitted modules have no static native injection; the exact emitted
        # bodies already own the frame and exception operations.
        "function_metadata": metadata,
        "source_lowering_counts": counts,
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
    from msgspec.structs import replace
    from molt.cli.backend_execution import _write_backend_ir_lease
    from molt.cli.models import _FrontendModuleResultTimings
    from molt.cli.frontend_worker import _lower_issued_class_bodies, _phase_timeout

    table = frontend.syntax_facts
    catalog = frontend.module_source_catalog
    if table is None or registry is None or not catalog.body_sources:
        return {}
    execution = frontend.prepared_frontend_run_ticket.frontend_layer_execution_context
    metadata = execution.module_graph_metadata
    integration = frontend.integration_state
    native_modules = {
        spec.module for spec in frontend.native_artifact_plan.native_module_init_specs()
    }
    candidates: dict[str, ProgramInitializer] = {}
    sources: list[ProgramCallableSource] = []
    for module in frontend.module_order:
        row = registry.row_of(module)
        source = catalog.body_sources.get(module)
        if row is None or source is None:
            continue
        namespace = integration.module_namespace_facts.get(module)
        premise = namespace.premise if namespace is not None else None
        import_hook: ProgramImportHook = (
            "canonical"
            if not integration.import_redirects.import_hook_writers
            and namespace is not None
            and premise is not None
            and not premise.code_rebinding
            and not namespace.initializer_star_import
            and "__builtins__" not in namespace.initializer_bindings
            and namespace.stable_reason("__builtins__") is None
            else "observe_frame"
        )
        declaration = catalog.namespace_declarations[module]
        if declaration.has_callable_bodies:
            sources.append(
                ProgramCallableSource(
                    module=module, source=source, import_hook=import_hook
                )
            )
        # The selected source owns its functions. Native publication and
        # support slicing own different module initialization effects.
        if source.support_roots or module in native_modules:
            continue
        shape = declaration.initializer
        if shape != "literal" and (shape != "ordered" or module == entry_module):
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
            callable_supply=None,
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
                import_hook=import_hook,
                # Proving a stable frame requires resolving computed getters.
                frame_locals="may_write",
            ),
        )
    fixed_imports = tuple(
        ProgramFixedImport(
            name=row.name,
            probe_fromlist=registry.requires_fromlist_path_probe(row.name),
        )
        for row in registry.rows
        if registry.closed_import_id(row.name) is not None
    )
    published = table.publish_initializers(
        target_python,
        execution.target_sys_platform,
        tuple(candidates.values()),
        fixed_imports=fixed_imports,
        hold_for_link=hold_for_link,
        request_callables=True if execution.project_root is not None else None,
    )
    if published is None:
        return {}
    store, records = published
    ready = {
        record.publication.context.module: record
        for record in records
        if record.pending_callables is None
    }
    method_timings: dict[str, _FrontendModuleResultTimings] = {}
    if any(record.pending_callables is not None for record in records):
        assert execution.project_root is not None
        with contextlib.ExitStack() as temporary_leases:
            completions = []
            source_parses = set()
            for record in records:
                pending = record.pending_callables
                if pending is None:
                    continue
                module = record.publication.context.module
                candidate = candidates[module]
                if record.source_parsed:
                    source_parses.add(module)
                try:
                    with _phase_timeout(
                        execution.frontend_phase_timeout,
                        phase_name=f"frontend method bodies ({module})",
                    ):
                        lowered = _lower_issued_class_bodies(
                            candidate, pending, execution
                        )
                except TimeoutError as error:
                    raise SourceBodyPublicationError(str(error)) from error
                if lowered is not None:
                    program, locations, method_timings[module] = lowered
                    lease = _write_backend_ir_lease(execution.project_root, program)
                    temporary_leases.callback(lease.path.unlink, missing_ok=True)
                    candidate = replace(
                        candidate,
                        callable_supply=ProgramInitializerCallableSupply(
                            lease_path=str(lease.path),
                            function_digests=program.digest_hex(),
                            locations=locations,
                        ),
                    )
                completions.append(candidate)
            completed = table.publish_initializers(
                target_python,
                execution.target_sys_platform,
                tuple(completions),
                fixed_imports=fixed_imports,
                hold_for_link=hold_for_link,
            )
            if completed is None or completed[0] != store:
                raise SourceBodyPublicationError(
                    "callable body publication lost its compiler"
                )
            for record in completed[1]:
                module = record.publication.context.module
                ready[module] = (
                    replace(record, source_parsed=True)
                    if module in source_parses and not record.source_parsed
                    else record
                )

    for answer_row in table.publish_callables(
        target_python,
        execution.target_sys_platform,
        tuple(source for source in sources if source.module not in ready),
        fixed_imports,
        store,
    ):
        if answer_row.record is not None:
            lease = catalog.leases[answer_row.module]
            catalog.source_body_publications[answer_row.module] = SourceBodyPublication(
                store,
                answer_row.record,
                lease.source_sha256,
                lease.path,
            )

    def admit(module: str) -> dict[str, Any]:
        candidate, record = candidates[module], ready[module]

        def materialize(digest: str) -> bytes:
            answer = table.publish_initializers(
                target_python,
                execution.target_sys_platform,
                (candidate,),
                fixed_imports=fixed_imports,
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

        result = read_module_initializer(
            store,
            candidate,
            record,
            catalog.leases[module],
            target_minor=target_python.feature_version[1],
            platform=execution.target_sys_platform,
            materialize=materialize if hold_for_link else None,
        )

        if module in method_timings:
            result["issued_method_timings"] = method_timings[module]
        return result

    return {
        module: admit(module) for module in frontend.module_order if module in ready
    }

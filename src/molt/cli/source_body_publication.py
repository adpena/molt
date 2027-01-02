"""Publish complete initializers and the remaining ordinary source bodies."""

from __future__ import annotations

import hashlib
import re
from collections.abc import Callable, Iterable
from dataclasses import dataclass
from pathlib import Path
from typing import TYPE_CHECKING, Any

import msgspec

from molt.backend_protocol_generated import (
    ProgramApplicationEntries,
    ProgramCallableSource,
    ProgramFixedImport,
    ProgramFrameLocals,
    ProgramImportHook,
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
    from molt.compiler_analysis.python_namespace_graph import PythonNamespacePremise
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


def _frame_locals(premise: PythonNamespacePremise | None) -> ProgramFrameLocals:
    return (
        "stable"
        if premise is not None and premise.frame_locals_writer is None
        else "may_write"
    )


def inline_callable_bodies(
    text: str,
    module: str,
    filename: str,
    version: tuple[int, int],
    execution_kind: str,
    premise: PythonNamespacePremise | None,
) -> SourceCallableBodies | None:
    """Use the selected source producer for an in-memory compilation unit."""
    from molt.cli.syntax_facts import SyntaxFactsRefusal
    from molt.target_python import (
        _parse_target_python_version,
        diagnose_rejected_source,
    )

    lease = _ModuleSourceLease.inline(Path(filename), text)
    target = _parse_target_python_version(f"{version[0]}.{version[1]}")
    try:
        publication = publish_callable_source(
            lease,
            module,
            filename,
            target,
            "imported" if execution_kind == "imported" else "main",
            premise,
        )
    except SyntaxFactsRefusal:
        diagnose_rejected_source(text, filename=filename, target_python=target)
        raise
    return publication.read(lease, target.minor) if publication is not None else None


def publish_callable_source(
    lease: _ModuleSourceLease,
    module: str,
    filename: str,
    target: TargetPythonVersion,
    mode: ProgramInitializerMode,
    premise: PythonNamespacePremise | None,
) -> SourceBodyPublication | None:
    """Issue a single source revision without a closed module registry."""
    from molt.cli.syntax_facts import default_syntax_facts_table

    table = default_syntax_facts_table()
    source = table.source_request(lease.read(), None, package=module.rpartition(".")[0])
    # Inline compilation has no registry to qualify an import hook.
    context = ProgramInitializerContext(
        module=module,
        symbol=module_init_symbol(module),
        function_prefix=module_function_prefix(module),
        filename=filename,
        mode=mode,
        requires_app_bindings=False,
        global_layout=(),
        import_hook="observe_frame",
        frame_locals=_frame_locals(premise),
        own_namespace_deletes=(),
    )
    store = table.publication_store()
    (answer,) = table.publish_callables(
        target,
        None,
        (ProgramCallableSource(source=source, context=context),),
        (),
        store,
    )
    if answer.record is None:
        return None
    return SourceBodyPublication(store, answer.record, lease.source_sha256, lease.path)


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


def _read_application_body(
    store: Path, plan: ProgramApplicationEntries, body: ProgramInitializerBody
) -> FunctionWireSeed:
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
    return _read_module_body(
        store, body, facts, header, None, retained=plan.hold_for_link
    )


def read_text_bodies(
    store: Path,
    plan: ProgramApplicationEntries,
    records: tuple[ProgramInitializerBody, ...],
) -> tuple[FunctionWireSeed, ...]:
    """The bodies of the texts that `eval` and `exec` calls run."""
    try:
        seeds = tuple(_read_application_body(store, plan, body) for body in records)
        for seed in seeds:
            if (
                not str(seed.function.get("name")).startswith("pytext.")
                or seed.function.get("module") is not None
                or seed.function.get("is_extern", False)
            ):
                raise ValueError("a text body has a different owner")
        return seeds
    except (OSError, ValueError, msgspec.DecodeError) as error:
        raise SourceBodyPublicationError(str(error)) from error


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
            seed = _read_application_body(store, plan, body)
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
            # The initializer's declaration table states which code objects
            # it owns; the issuer reserved each symbol. Read that table, not
            # the symbol's spelling.
            if not isinstance(name, str):
                raise ValueError("module declaration has no executable owner")
            declaration = initializer.initializer.declarations.get(name)
            if (
                declaration is None
                or name in function_names
                or function.get("module") != context.module
                or function.get("source_file") != context.filename
            ):
                raise ValueError("module declaration has no executable owner")
            metadata[name] = declaration.metadata(function)
            function_names.add(name)
            seeds.append(seed)
            record_code_slots(facts)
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
        # The host contract needs one carrier even for an empty export set.
        if context.requires_app_bindings and declarations:
            raise SourceBodyPublicationError("initializer lacks app callable bindings")
        metadata[context.symbol] = {"app_callable_bindings": []}
    counts = {
        "rust_modules": 1,
        "rust_module_initializers": 1,
        "rust_bodies": len(seeds),
        "rust_ops": rust_operations,
        "rust_initializer_source_reparses": int(record.source_parsed),
    }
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
        "source_body_owners": {
            "accepted": [
                item.owner
                for item in initializer.initializer.declarations.values()
                if item.owner is not None
            ],
        },
    }


def _root_causes(roots: Iterable[tuple[str, int]]) -> str:
    """Each independent cause that Rust reported, with its first line."""
    first: dict[str, int] = {}
    for cause, line in roots:
        first.setdefault(cause, line)
    return ", ".join(f"{cause} (line {line})" for cause, line in first.items())


def publish_module_initializers(
    frontend: _PreparedFrontendPipelineBundle,
    registry: ModuleRegistry | None,
    entry_module: str,
    target_python: TargetPythonVersion,
    *,
    requires_app_bindings: bool,
    hold_for_link: bool = False,
) -> dict[str, dict[str, Any]]:
    """Collect complete initializers before offering modules to Python workers."""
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
        filename = metadata.logical_source_path_by_module[module]
        mode: ProgramInitializerMode
        if module != entry_module:
            mode = "imported"
        elif frontend.spawn_enabled:
            mode = "main_unless_spawning"
        else:
            mode = "main"
        context = ProgramInitializerContext(
            module=module,
            symbol=module_init_symbol(module),
            function_prefix=module_function_prefix(module),
            filename=filename,
            mode=mode,
            requires_app_bindings=requires_app_bindings and module == entry_module,
            global_layout=row.globals,
            import_hook=import_hook,
            frame_locals=_frame_locals(premise),
            own_namespace_deletes=(
                namespace.own_namespace_deletes if namespace is not None else ()
            ),
        )
        if declaration.needs_body_publication:
            sources.append(ProgramCallableSource(source=source, context=context))
        if source.support_roots or module in native_modules:
            continue
        candidates[module] = ProgramInitializer(
            source=source,
            context=context,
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
    )
    if published is None:
        return {}
    store, records = published
    # The lowering's typed result decides ownership. A refused module keeps
    # its transitional lowering; the build diagnostic counts it by reason.
    ready = {
        record.publication.context.module: record
        for record in records
        if record.refusal is None
    }
    refusals = catalog.rust_refusals
    for module in frontend.module_order:
        if module not in ready:
            refusals[module] = "Rust does not initialize this kind of module"
    for record in records:
        if (refusal := record.refusal) is not None:
            refusals[record.publication.context.module] = _root_causes(
                [
                    (site.reason, site.site.line)
                    for site in refusal.sites
                    if site.provenance == "root"
                ]
                or [(refusal.reason, refusal.line)]
            )
    for answer_row in table.publish_callables(
        target_python,
        execution.target_sys_platform,
        tuple(source for source in sources if source.context.module not in ready),
        fixed_imports,
        store,
    ):
        bodies = _root_causes(
            (row.cause, (row.site or row.owner).line)
            for row in answer_row.refusals
            if row.provenance == "root"
        )
        if bodies:
            refusals[answer_row.module] += f"; in its functions: {bodies}"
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

        return result

    return {
        module: admit(module) for module in frontend.module_order if module in ready
    }

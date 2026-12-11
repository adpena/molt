from __future__ import annotations

from molt.compiler_analysis.python_function_kind import ModuleFunctionIndex

from molt.cli.source_body_publication import SourceBodyPublication
from molt.compat import CompatibilityError, CompatibilityReporter
from molt.frontend.diagnostics import (
    FrontendDiagnostic,
    FrontendRejection,
    raise_compatibility_error,
)
from molt.backend_protocol_generated import (
    ProgramLoweringProvider,
    ProgramSourceInput,
    SyntaxFactsSource,
)
from molt.compilation_target import (
    Target,
    artifact_triple,
    is_wasm_target,
    resolve_artifact_target,
)
from molt.cli.syntax_facts import (
    SyntaxFactsError,
    SyntaxFactsTable,
    build_syntax_facts_table,
    close_producer_host,
    operation_syntax_facts_table,
)
from molt.default_paths import _default_molt_cache

import json
import os
import time
from _thread import LockType
from concurrent.futures import Future
from contextlib import nullcontext
from dataclasses import dataclass, field, replace
from pathlib import Path
from threading import Lock
from types import MappingProxyType
from typing import (
    Any,
    Callable,
    Collection,
    Mapping,
    MutableMapping,
    Sequence,
    TYPE_CHECKING,
)

from molt.type_facts import TypeFacts, load_type_facts

from molt.cli.closed_world_bindings import ModuleNamespaceFacts
from molt.cli.cache_fingerprints import _source_tree_fingerprint_transaction
from molt.cli import frontend_execution as _frontend_execution
from molt.cli import frontend_parallel as _frontend_parallel
from molt.cli import progress as _progress
from molt.cli import typecheck as _typecheck
from molt.cli.build_diagnostics import (
    _build_build_diagnostics_payload,
    _emit_build_diagnostics_for_result,
    _record_frontend_timing_item,
)
from molt.cli.build_output_layout import (
    _resolve_build_output_layout,
    _resolve_out_dir,
    _resolve_output_roots,
    artifacts_identity,
)
from molt.cli.external_native import (
    _external_native_artifact_error_summary,
    _resolve_external_package_native_artifact_plan,
    _resolve_import_admission_policy,
)
from molt.cli.models import ModuleSyntaxErrorInfo
from molt.cli.module_cache import _build_scoped_lowering_inputs
from molt.cli.module_graph import (
    _build_frontend_module_costs,
    _materialize_import_plan,
    _prepare_entry_module_graph,
)
from molt.cli.module_dependencies import _reverse_module_dependencies
from molt.cli.owner_scans import wire_owner_scan_premise
from molt.cli.module_resolution import _ImportScanDiagnostics, _ModuleResolutionCache
from molt.cli.module_stdlib_policy import _build_stdlib_like_module_flags
from molt.cli.module_source import (
    PythonSourceChangedError,
    PythonSourceSnapshot,
    _ModuleSourceCatalog,
    _ModuleSourceLease,
)
from molt.compiler_analysis.python_namespace_writes import (
    PythonOwnNamespaceWrites,
    python_package_name,
)
from molt.compiler_analysis.python_namespace_graph import (
    PythonNamespacePremise,
    SourceModuleNames,
)
from molt.cli.frontend_integration import module_global_layout
from molt.cli.build_request import (
    BuildProfile,
    EmitMode,
    TypeHintPolicy,
)
from molt.cli.models import (
    ModuleReason,
    RuntimeImportMachinery,
    _BuildDiagnosticsContext,
    _BinaryImageScope,
    _ExternalPackageNativeArtifactPlan,
    _FrontendIntegrationState,
    _FrontendParallelConfig,
    _FrontendTimingRecorderConfig,
    _ImportPlan,
    _ModuleGraphMetadata,
    _ModuleGraphScanAuthority,
    _PreparedBuildConfig,
    _PreparedBuildPreamble,
    _PreparedBuildRoots,
    _PreparedEntryModuleGraph,
    _PreparedFrontendRunTicket,
    _ResolvedBuildEntry,
    _ScopedLoweringInputs,
)
from molt.cli.build_output_layout import _BuildOutputLayout
from molt.cli.output import CliFailure as _CliFailure
from molt.cli.output import fail as _fail
from molt.target_python import TargetPythonVersion

if TYPE_CHECKING:
    from molt.cli.backend_ir import _PreparedBackendIR
    from molt.frontend.lowering.exception_lowering import SyntaxErrorName
    from molt.frontend import ClassId, ClassModel


@dataclass(frozen=True)
class _PreparedBuildModuleOutputs:
    import_plan: "_ImportPlan"
    output_layout: _BuildOutputLayout


@dataclass(frozen=True)
class _PreparedFrontendAnalysis:
    module_graph_metadata: _ModuleGraphMetadata
    module_deps: dict[str, set[str]]
    module_source_catalog: _ModuleSourceCatalog
    module_functions: ModuleFunctionIndex
    syntax_error_modules: dict[str, "ModuleSyntaxErrorInfo"]
    module_order: list[str]
    reverse_module_deps: dict[str, set[str]]
    has_back_edges: bool
    module_layers: list[list[str]]
    module_dep_closures: dict[str, frozenset[str]]
    scc_serial_modules: frozenset[str] = frozenset()
    # IdentityMask words per module: the builtins its global loads always find.
    module_builtins: dict[str, tuple[int, ...]] = field(default_factory=dict)


@dataclass(frozen=True)
class _PreparedFrontendLoweringConfig:
    type_facts: TypeFacts | None
    known_classes: dict[ClassId, ClassModel]
    scoped_lowering_inputs: _ScopedLoweringInputs
    module_graph_metadata: _ModuleGraphMetadata
    frontend_module_costs: Mapping[str, float]
    stdlib_like_by_module: Mapping[str, bool]
    enable_phi: bool
    module_chunk_max_ops: int
    module_chunking: bool
    frontend_parallel_config: _FrontendParallelConfig
    frontend_parallel_layers: list[dict[str, Any]]
    frontend_parallel_worker_timings: list[dict[str, Any]]


@dataclass(frozen=True)
class _PreparedBuildCallbacks:
    record_frontend_timing: Callable[..., None]
    build_diagnostics_payload: Callable[[], tuple[dict[str, Any] | None, Path | None]]
    set_binary_image_closure_payload: Callable[[Mapping[str, Any] | None], None]
    record_binary_image_analysis: Callable[[str, Mapping[str, Any] | None], None]


@dataclass(slots=True)
class _FrontendMaterialization:
    lock: LockType = field(default_factory=Lock, repr=False)
    request: tuple[object, ...] | None = None
    outcome: Future[tuple[_PreparedBackendIR | None, _CliFailure | None]] = field(
        default_factory=Future, repr=False
    )


@dataclass(frozen=True, slots=True)
class _PreparedFrontendPipelineBundle:
    prepared_frontend_run_ticket: _PreparedFrontendRunTicket
    module_graph: Mapping[str, Path]
    module_source_catalog: _ModuleSourceCatalog
    runtime_import_dispatch_roots: Collection[str]
    stdlib_allowlist: Collection[str]
    spawn_enabled: bool
    output_layout: _BuildOutputLayout
    known_modules: Collection[str]
    module_order: Sequence[str]
    integration_state: _FrontendIntegrationState
    build_diagnostics_payload: Callable[[], tuple[dict[str, Any] | None, Path | None]]
    record_binary_image_analysis: Callable[[str, Mapping[str, Any] | None], None]
    artifacts_root: Path
    native_artifact_plan: _ExternalPackageNativeArtifactPlan
    syntax_facts: SyntaxFactsTable | None = None
    materialization: _FrontendMaterialization = field(
        default_factory=_FrontendMaterialization, compare=False, repr=False
    )


def _output_base_for_entry(entry_module: str, source_path: Path) -> str:
    base = entry_module.rsplit(".", 1)[-1] or source_path.stem
    if base == "__main__" and "." in entry_module:
        base = entry_module.rsplit(".", 2)[-2]
    return base


def _syntax_error_info_from_exception(exc: SyntaxError) -> ModuleSyntaxErrorInfo:
    from molt.frontend.lowering.exception_lowering import SYNTAX_ERROR_ATTRIBUTES

    name: SyntaxErrorName
    if type(exc) is TabError:
        name = "TabError"
    elif type(exc) is IndentationError:
        name = "IndentationError"
    elif type(exc) is SyntaxError:
        name = "SyntaxError"
    else:
        raise TypeError("module parser returned a non-builtin SyntaxError subclass")
    constructed = type(exc)(*exc.args)
    overrides = []
    for attribute in SYNTAX_ERROR_ATTRIBUTES:
        actual = getattr(exc, attribute)
        initial = getattr(constructed, attribute)
        if type(actual) is not type(initial) or actual != initial:
            overrides.append((attribute, actual))
    return ModuleSyntaxErrorInfo(
        exception_name=name,
        args=exc.args,
        attribute_overrides=tuple(overrides),
    )


def _prepare_build_module_outputs(
    *,
    prepared_module_graph: _PreparedEntryModuleGraph | _ImportPlan,
    module_reasons: MutableMapping[str, set[ModuleReason]],
    stdlib_root: Path,
    artifacts_root: Path,
    entry_module: str,
    diagnostics_enabled: bool,
    target: Target,
    trusted: bool,
    split_runtime: bool,
    require_linked: bool,
    linked: bool,
    linked_output: str | None,
    emit: EmitMode | None,
    output: str | None,
    emit_ir: str | None,
    bin_root: Path,
    output_root: Path,
    output_base: str,
    out_dir_path: Path | None,
    project_root: Path,
) -> tuple[_PreparedBuildModuleOutputs | None, str | None]:
    try:
        selected_target = (
            prepared_module_graph.settled_graph.target
            if isinstance(prepared_module_graph, _ImportPlan)
            else prepared_module_graph.target
        )
        if selected_target != target:
            raise ValueError(
                "prepared source closure target changed before materialization"
            )
        if isinstance(prepared_module_graph, _ImportPlan):
            import_plan = prepared_module_graph
        else:
            import_plan = _materialize_import_plan(
                prepared_module_graph=prepared_module_graph,
                module_reasons=module_reasons,
                stdlib_root=stdlib_root,
                artifacts_root=artifacts_root,
                entry_module=entry_module,
                diagnostics_enabled=diagnostics_enabled,
            )
    except ValueError as exc:
        return None, str(exc)
    try:
        output_layout = _resolve_build_output_layout(
            target=target,
            trusted=trusted,
            split_runtime=split_runtime,
            require_linked=require_linked,
            linked=linked,
            linked_output=linked_output,
            emit=emit,
            output=output,
            emit_ir=emit_ir,
            artifacts_root=artifacts_root,
            bin_root=bin_root,
            output_root=output_root,
            output_base=output_base,
            out_dir_path=out_dir_path,
            project_root=project_root,
        )
    except ValueError as exc:
        return None, str(exc)
    return _PreparedBuildModuleOutputs(
        import_plan=import_plan,
        output_layout=output_layout,
    ), None


@_source_tree_fingerprint_transaction()
def _prepare_frontend_analysis(
    *,
    module_graph: Mapping[str, Path],
    scan_authority: _ModuleGraphScanAuthority,
    module_graph_metadata: _ModuleGraphMetadata,
    module_resolution_cache: "_ModuleResolutionCache",
    entry_module: str,
    json_output: bool,
    target_python: TargetPythonVersion,
    dependency_known_modules: Collection[str] = (),
    dependency_native_modules: Collection[str] = (),
) -> tuple[_PreparedFrontendAnalysis | None, _CliFailure | None]:
    scan_authority.validate_graph(module_graph)
    source_authorities = scan_authority.by_module
    program_sources: list[ProgramSourceInput] = []
    module_source_leases: dict[str, _ModuleSourceLease] = {}
    namespace_declarations: dict[str, SourceModuleNames] = {}
    namespace_own_writes: dict[str, PythonOwnNamespaceWrites] = {}
    module_functions: ModuleFunctionIndex = {}
    syntax_error_modules: dict[str, ModuleSyntaxErrorInfo] = {}
    # One wave describes every module of the graph; most are already in the
    # operation's table from discovery.
    syntax_facts = module_resolution_cache.syntax_facts
    snapshots: dict[str, PythonSourceSnapshot] = {}
    source_body_publications: dict[str, SourceBodyPublication] = {}
    initializer_sources: dict[str, SyntaxFactsSource] = {}
    literal_initializers: set[str] = set()
    module_is_package = module_graph_metadata.module_is_package_by_module
    for module_name, module_path in module_graph.items():
        try:
            authority = source_authorities[module_name]
            snapshot = module_resolution_cache.source_cache.pop(
                authority.source_path, None
            )
            if snapshot is None or snapshot.sha256 != authority.source_sha256:
                snapshot = PythonSourceSnapshot.capture(module_path)
            snapshots[module_name] = snapshot
            # The lowered selection's raw namespace summary rides the same
            # wave as the module's declarations.
            syntax_facts.expect(
                snapshot.text,
                target_python,
                snapshot.path,
                utf8_file=snapshot.utf8_file,
                package=python_package_name(
                    module_name, is_package=module_is_package[module_name]
                ),
                support_roots=source_authorities[module_name].body_selection.roots,
            )
        except (OSError, SyntaxError, UnicodeDecodeError):
            # The module's own load below reports it.
            continue
    syntax_facts.flush()
    for module_name, module_path in module_graph.items():
        try:
            snapshot = snapshots.get(module_name) or PythonSourceSnapshot.capture(
                module_path
            )
            filename = module_graph_metadata.logical_source_path_by_module[module_name]
            source_authorities[module_name].validate_generation(snapshot.sha256)
            module_source_leases[module_name] = _ModuleSourceLease.path_backed(
                module_path, snapshot=snapshot
            )
            # Even a refused source backs an import stub tied to these bytes.
            source_text = snapshot.text_for_filename(filename)
            authority = source_authorities[module_name]
            is_package = module_is_package[module_name]
            source_request = syntax_facts.source_request(
                source_text,
                snapshot.path if snapshot.utf8_file else None,
                package=python_package_name(module_name, is_package=is_package),
                support_roots=authority.body_selection.roots,
            )
            if names := syntax_facts.names(
                source_text,
                target_python,
                snapshot.path,
                utf8_file=snapshot.utf8_file,
            ):
                namespace_declarations[module_name] = names
                if not authority.body_selection.roots:
                    if names.initializer == "literal" or (
                        names.initializer == "ordered" and module_name != entry_module
                    ):
                        if names.initializer == "literal":
                            literal_initializers.add(module_name)
                        initializer_sources[module_name] = source_request
                    companion = syntax_facts.stored_source_body(
                        source_text, target_python
                    )
                    if companion is not None:
                        store, producer_fingerprint, record = companion
                        source_body_publications[module_name] = SourceBodyPublication(
                            store,
                            producer_fingerprint,
                            record,
                            snapshot.sha256,
                            module_source_leases[module_name].path,
                        )
            if authority.namespace_own_line is not None:
                namespace_own_writes[module_name] = PythonOwnNamespaceWrites(
                    authority.namespace_own_names
                )
            elif module_name in literal_initializers:
                # A complete literal initializer has no deferred writers.
                namespace_own_writes[module_name] = PythonOwnNamespaceWrites(
                    frozenset()
                )
            else:
                own_summary = syntax_facts.namespace_summary(
                    source_text,
                    target_python,
                    snapshot.path,
                    utf8_file=snapshot.utf8_file,
                    package=source_request.package,
                    support_roots=source_request.support_roots,
                )
                if own_summary is not None:
                    namespace_own_writes[module_name] = PythonOwnNamespaceWrites.of(
                        own_summary
                    )
            if authority.body_selection.roots:
                functions = syntax_facts.selected_functions(
                    source_text,
                    target_python,
                    snapshot.path,
                    utf8_file=snapshot.utf8_file,
                    package=source_request.package,
                    support_roots=source_request.support_roots,
                )
                refusal = "native_support_selection_refused"
            else:
                functions = names.functions if names is not None else None
                refusal = "source_declarations_refused"
            if functions is None:
                counts = syntax_facts.stats.module_declaration_refusals
                counts[refusal] = counts.get(refusal, 0) + 1
            else:
                syntax_facts.stats.module_declaration_rows += len(functions)
                module_functions[module_name] = {
                    function.name: function for function in functions
                }
            if names is None or authority.body_selection.roots and functions is None:
                refused = syntax_facts.source_refusal(source_text, target_python)
                if refused is not None and refused.kind == "docstring_encoding":
                    points = refused.docstring_code_points
                    assert points is not None
                    try:
                        "".join(map(chr, points)).expandtabs().encode("utf-8")
                    except UnicodeEncodeError as error:
                        if module_name == entry_module:
                            return None, _fail(
                                f"  File {filename!r}, line {refused.lineno}\n"
                                f"UnicodeEncodeError: {error}",
                                json_output,
                                code=1,
                                command="build",
                            )
                        syntax_error_modules[module_name] = ModuleSyntaxErrorInfo(
                            "UnicodeEncodeError", error.args, ()
                        )
                        continue
                    raise AssertionError(
                        "admitted docstring encoding refusal was encodable"
                    )
                if refused is not None and refused.kind == "module_scope_nonlocal":
                    raise_compatibility_error(
                        CompatibilityReporter(source_path=filename),
                        refused,
                        FrontendRejection(
                            FrontendDiagnostic.SYNTAX_FORM,
                            "nonlocal declarations at module scope",
                        ),
                    )
                module_resolution_cache.parse_module_ast(
                    module_path,
                    source_text,
                    filename=filename,
                    retain=False,
                    target_python=target_python,
                )
                raise SyntaxFactsError(
                    f"the compiler refused the source inventory for {module_path}"
                )
            premise = authority.namespace_premise or PythonNamespacePremise(
                None, 0, 0, ()
            )
            program_sources.append(
                ProgramSourceInput(
                    name=module_name,
                    context_name=module_name,
                    resolver_context=None,
                    source=source_request,
                    is_package=is_package,
                    canonical_imports=True,
                    namespace_reflected=premise.namespace_reflected,
                    native_class_preparation=True,
                    premise=wire_owner_scan_premise(premise.scan_view(names.universe)),
                )
            )
        except SyntaxError as exc:
            if module_name == entry_module:
                return None, _fail(
                    f"Syntax error in {module_path}: {exc}",
                    json_output,
                    command="build",
                )
            syntax_error_modules[module_name] = _syntax_error_info_from_exception(exc)
            module_functions.pop(module_name, None)
            continue
        except CompatibilityError as exc:
            return None, _fail(str(exc), json_output, command="build")
        except (OSError, PythonSourceChangedError, SyntaxFactsError) as exc:
            return None, _fail(
                f"Failed to read module {module_path}: {exc}",
                json_output,
                command="build",
            )
    native = frozenset(dependency_native_modules)
    try:
        plan = syntax_facts.lowering_plan(
            target_python,
            module_resolution_cache.target_sys_platform,
            tuple(program_sources),
            tuple(
                ProgramLoweringProvider(
                    name=module,
                    kind="refused_source"
                    if module in syntax_error_modules
                    else "native_artifact"
                    if module in native
                    else "namespace",
                )
                for module in sorted(
                    (set(dependency_known_modules) - module_graph.keys())
                    | syntax_error_modules.keys()
                )
            ),
        )
    except SyntaxFactsError as exc:
        return None, _fail(str(exc), json_output, command="build")
    closures = tuple(
        frozenset(plan.closure_names[slot] for slot in row.modules)
        for row in plan.closures
    )
    module_deps = {row.name: set(row.dependencies) for row in plan.modules}
    module_dep_closures: dict[str, frozenset[str]] = {}
    for row in plan.modules:
        assert row.closure is not None
        module_dep_closures[row.name] = closures[row.closure]
    for module in syntax_error_modules:
        module_deps[module] = set()
        module_dep_closures[module] = frozenset({module})
    module_layers = [list(stage.modules) for stage in plan.stages]
    if syntax_error_modules:
        module_layers.insert(0, sorted(syntax_error_modules))
    scc_serial_modules = frozenset(
        module for stage in plan.stages if stage.cycle for module in stage.modules
    )
    module_order = [module for layer in module_layers for module in layer]
    module_source_catalog = _ModuleSourceCatalog(
        leases=module_source_leases,
        source_body_publications=source_body_publications,
        initializer_sources=initializer_sources,
        import_topology=module_resolution_cache.import_topology,
        namespace_declarations=namespace_declarations,
        namespace_own_writes=namespace_own_writes,
    )
    return _PreparedFrontendAnalysis(
        module_graph_metadata=module_graph_metadata,
        module_deps=module_deps,
        module_source_catalog=module_source_catalog,
        module_functions=module_functions,
        syntax_error_modules=syntax_error_modules,
        module_order=module_order,
        reverse_module_deps=_reverse_module_dependencies(module_deps, module_graph),
        has_back_edges=bool(scc_serial_modules),
        module_layers=module_layers,
        module_dep_closures=module_dep_closures,
        scc_serial_modules=scc_serial_modules,
        module_builtins={row.name: tuple(row.builtins) for row in plan.modules},
    ), None


def _prepare_frontend_lowering_config(
    *,
    analysis: _PreparedFrontendAnalysis,
    type_facts_path: str | None,
    type_hint_policy: TypeHintPolicy,
    module_graph: Mapping[str, Path],
    source_path: Path,
    json_output: bool,
    warnings: list[str],
    known_modules: Collection[str],
    direct_call_modules: Collection[str],
    native_callable_exports: Mapping[str, Mapping[str, Any]] | None,
    native_python_exports: Collection[str] | None = None,
    native_support_function_roots_by_module: Mapping[str, Sequence[str]] | None = None,
    frontend_parallel_details: dict[str, Any],
    frontend_phase_timeout: float | None,
) -> tuple[_PreparedFrontendLoweringConfig | None, _CliFailure | None]:
    module_source_catalog = analysis.module_source_catalog
    type_facts: TypeFacts | None = None
    # Source annotations are lowered by the frontend in their lexical context.
    # Ordinary builds must not synthesize whole-scope hints from assignments or
    # change semantics according to ambient checker availability/configuration.
    if type_facts_path is None and type_hint_policy == "trust":
        type_check_start = time.perf_counter()
        ty_ok, ty_output = _typecheck._run_ty_check(source_path)
        frontend_parallel_details.setdefault("pipeline_stage_ms", {})[
            "validate_type_hints"
        ] = round(max(0.0, (time.perf_counter() - type_check_start) * 1000.0), 6)
        if not ty_ok:
            return None, _fail(
                f"ty check failed; refusing trusted build. {ty_output}",
                json_output,
                command="build",
            )
    if type_facts_path is not None:
        facts_path = Path(type_facts_path)
        if not facts_path.exists():
            return None, _fail(
                f"Type facts not found: {facts_path}",
                json_output,
                command="build",
            )
        try:
            type_facts = load_type_facts(facts_path)
            if type_hint_policy != "ignore":
                for name in (
                    type_facts.modules.keys() & module_source_catalog.leases.keys()
                ):
                    source_hash = type_facts.modules[name].source_sha256
                    if (
                        source_hash is not None
                        and source_hash
                        != module_source_catalog.leases[name].source_sha256
                    ):
                        raise ValueError(
                            f"source for {name!r} changed since its type facts were exported"
                        )
        except (OSError, json.JSONDecodeError, ValueError) as exc:
            return None, _fail(
                f"Failed to load type facts: {exc}",
                json_output,
                command="build",
            )

    known_classes: dict[ClassId, ClassModel] = {}
    scoped_lowering_inputs = _build_scoped_lowering_inputs(
        module_graph,
        module_dep_closures=analysis.module_dep_closures,
        known_modules=known_modules,
        direct_call_modules=direct_call_modules,
        native_callable_exports=native_callable_exports,
        native_python_exports=native_python_exports,
        native_support_function_roots_by_module=(
            native_support_function_roots_by_module
        ),
        type_facts=type_facts,
    )
    # Refused imports still need runtime provider metadata, but no source job.
    source_jobs = module_graph.keys() - analysis.syntax_error_modules.keys()
    frontend_module_costs = MappingProxyType(
        _build_frontend_module_costs(
            source_jobs,
            module_graph=module_graph,
            module_source_catalog=module_source_catalog,
            module_deps=analysis.module_deps,
        )
    )
    stdlib_like_by_module = MappingProxyType(
        _build_stdlib_like_module_flags(module_graph)
    )
    module_graph_metadata = replace(
        analysis.module_graph_metadata,
        frontend_module_costs=frontend_module_costs,
        stdlib_like_by_module=stdlib_like_by_module,
    )

    enable_phi = True
    # Module chunking splits a large module init into smaller callable pieces
    # that run eagerly and in order during module initialization, so every
    # module-level name (ABC among them) is defined before a downstream module
    # reads it. One body of _collections_abc grew to 23+ MB of native code
    # unsplit. Exception-heavy stdlib bootstrap bodies arrive at the backend
    # about 1.4x their frontend op count, so 1400 ops keeps them under the
    # backend's practical function size (MOLT_MODULE_CHUNK_OPS overrides).
    module_chunk_max_ops = 1400
    env_chunk_ops = os.environ.get("MOLT_MODULE_CHUNK_OPS")
    if env_chunk_ops:
        try:
            module_chunk_max_ops = max(0, int(env_chunk_ops))
        except ValueError:
            warnings.append(
                "Invalid MOLT_MODULE_CHUNK_OPS; "
                f"using default of {module_chunk_max_ops}."
            )
    module_chunking = module_chunk_max_ops > 0
    frontend_parallel_config = _frontend_parallel._resolve_frontend_parallel_config(
        module_count=len(source_jobs),
    )
    frontend_parallel_layers, frontend_parallel_worker_timings = (
        _frontend_parallel._initialize_frontend_parallel_details(
            frontend_parallel_details,
            frontend_parallel_config=frontend_parallel_config,
        )
    )
    return _PreparedFrontendLoweringConfig(
        type_facts=type_facts,
        known_classes=known_classes,
        scoped_lowering_inputs=scoped_lowering_inputs,
        module_graph_metadata=module_graph_metadata,
        frontend_module_costs=frontend_module_costs,
        stdlib_like_by_module=stdlib_like_by_module,
        enable_phi=enable_phi,
        module_chunk_max_ops=module_chunk_max_ops,
        module_chunking=module_chunking,
        frontend_parallel_config=frontend_parallel_config,
        frontend_parallel_layers=frontend_parallel_layers,
        frontend_parallel_worker_timings=frontend_parallel_worker_timings,
    ), None


def _prepare_build_callbacks(
    *,
    frontend_module_timings: list[dict[str, Any]],
    frontend_timing_enabled: bool,
    frontend_timing_raw: str,
    frontend_timing_threshold: float,
    json_output: bool,
    diagnostics_enabled: bool,
    diagnostics_start: float,
    phase_starts: dict[str, float],
    module_graph: Mapping[str, Path],
    module_graph_operation_counts: Mapping[str, int],
    module_reasons: Mapping[str, set[ModuleReason]],
    allocation_diagnostics_enabled: bool,
    frontend_parallel_details: dict[str, Any],
    profile: BuildProfile,
    backend_daemon_health: dict[str, Any] | None,
    backend_daemon_cached: bool | None,
    backend_daemon_cache_tier: str | None,
    backend_daemon_config_digest: str | None,
    diagnostics_path_spec: str,
    artifacts_root: Path,
    image_scope: _BinaryImageScope | None,
    entry_module: str,
    entry_path: Path,
    module_graph_import_queries: Mapping[str, Mapping[str, object]] | None = None,
    module_graph_stage_sec: Mapping[str, float] | None = None,
) -> _PreparedBuildCallbacks:
    binary_image_closure_payload: Mapping[str, Any] | None = None
    binary_image_analysis_payload: dict[str, Any] = {"schema_version": 1}

    def _set_binary_image_closure_payload(
        payload: Mapping[str, Any] | None,
    ) -> None:
        nonlocal binary_image_closure_payload
        binary_image_closure_payload = payload

    def _record_binary_image_analysis(
        stage: str,
        payload: Mapping[str, Any] | None,
    ) -> None:
        if payload is None:
            return
        binary_image_analysis_payload[stage] = dict(payload)

    timing_config = _FrontendTimingRecorderConfig(
        enabled=frontend_timing_enabled,
        raw=bool(frontend_timing_raw),
        threshold=frontend_timing_threshold,
        json_output=json_output,
    )

    def _record_frontend_timing(
        *,
        module_name: str,
        module_path: Path,
        visit_s: float,
        lower_s: float,
        total_s: float,
        timed_out: bool = False,
        detail: str | None = None,
    ) -> None:
        _progress.frontend_module(module_name, total_s, timed_out=timed_out)
        _record_frontend_timing_item(
            frontend_module_timings,
            config=timing_config,
            module_name=module_name,
            module_path=module_path,
            visit_s=visit_s,
            lower_s=lower_s,
            total_s=total_s,
            timed_out=timed_out,
            detail=detail,
        )

    def _build_diagnostics_payload() -> tuple[dict[str, Any] | None, Path | None]:
        return _build_build_diagnostics_payload(
            _BuildDiagnosticsContext(
                diagnostics_enabled=diagnostics_enabled,
                diagnostics_start=diagnostics_start,
                phase_starts=phase_starts,
                image_scope=image_scope,
                binary_image_closure=binary_image_closure_payload,
                binary_image_analysis=dict(binary_image_analysis_payload),
                module_graph=module_graph,
                module_graph_operation_counts=module_graph_operation_counts,
                module_graph_import_queries=module_graph_import_queries,
                module_graph_stage_sec=module_graph_stage_sec,
                module_reasons=module_reasons,
                frontend_module_timings=frontend_module_timings,
                allocation_diagnostics_enabled=allocation_diagnostics_enabled,
                frontend_parallel_details=frontend_parallel_details,
                profile=profile,
                backend_daemon_health=backend_daemon_health,
                backend_daemon_cached=backend_daemon_cached,
                backend_daemon_cache_tier=backend_daemon_cache_tier,
                backend_daemon_config_digest=backend_daemon_config_digest,
                diagnostics_path_spec=diagnostics_path_spec,
                artifacts_root=artifacts_root,
                entry_module=entry_module,
                entry_path=entry_path,
            )
        )

    return _PreparedBuildCallbacks(
        record_frontend_timing=_record_frontend_timing,
        build_diagnostics_payload=_build_diagnostics_payload,
        set_binary_image_closure_payload=_set_binary_image_closure_payload,
        record_binary_image_analysis=_record_binary_image_analysis,
    )


def _prepare_frontend_stage_state(
    *,
    prepared_build_preamble: _PreparedBuildPreamble,
    prepared_build_roots: _PreparedBuildRoots,
    prepared_build_config: _PreparedBuildConfig,
    resolved_build_entry: _ResolvedBuildEntry,
    json_output: bool,
    target: Target,
    verbose: bool,
    out_dir: str | None,
    trusted: bool,
    split_runtime: bool,
    require_linked: bool,
    linked: bool,
    linked_output: str | None,
    emit: EmitMode | None,
    output: str | None,
    emit_ir: str | None,
    type_facts_path: str | None,
    type_hint_policy: TypeHintPolicy,
    profile: BuildProfile,
    stdlib_profile: str,
    include_modules: tuple[str, ...],
    reuse_import_graph: bool,
) -> tuple[
    tuple[
        _ImportPlan,
        _PreparedBuildModuleOutputs,
        _PreparedFrontendAnalysis,
        _PreparedFrontendLoweringConfig,
        Callable[..., None],
        Callable[[], tuple[dict[str, Any] | None, Path | None]],
        Callable[[Mapping[str, Any] | None], None],
        Callable[[str, Mapping[str, Any] | None], None],
        Path,
    ]
    | None,
    _CliFailure | None,
]:
    source_path = resolved_build_entry.source_path
    entry_module = resolved_build_entry.entry_module
    module_roots = resolved_build_entry.module_roots
    stdlib_root = prepared_build_preamble.stdlib_root
    project_root = prepared_build_roots.project_root
    entry_tree = resolved_build_entry.entry_tree
    module_reasons = prepared_build_preamble.module_reasons
    diagnostics_enabled = prepared_build_preamble.diagnostics_enabled
    frontend_module_timings = prepared_build_preamble.frontend_module_timings
    frontend_timing_enabled = prepared_build_preamble.frontend_timing_enabled
    frontend_timing_raw = prepared_build_preamble.frontend_timing_raw
    frontend_timing_threshold = prepared_build_preamble.frontend_timing_threshold
    diagnostics_start = prepared_build_preamble.diagnostics_start
    phase_starts = prepared_build_preamble.phase_starts
    allocation_diagnostics_enabled = (
        prepared_build_preamble.allocation_diagnostics_enabled
    )
    frontend_parallel_details = prepared_build_preamble.frontend_parallel_details
    backend_daemon_health = prepared_build_preamble.backend_daemon_health
    backend_daemon_cached = prepared_build_preamble.backend_daemon_cached
    backend_daemon_cache_tier = prepared_build_preamble.backend_daemon_cache_tier
    backend_daemon_config_digest = prepared_build_preamble.backend_daemon_config_digest
    diagnostics_path_spec = prepared_build_preamble.diagnostics_path_spec
    warnings = prepared_build_preamble.warnings
    frontend_phase_timeout = prepared_build_config.frontend_phase_timeout
    import_admission_policy, import_admission_policy_error = (
        _resolve_import_admission_policy(
            external_module_roots=resolved_build_entry.external_module_roots,
            program_module_roots=resolved_build_entry.program_module_roots,
            json_output=json_output,
            defer_native_artifacts=True,
            target=target,
            target_python=prepared_build_config.target_python,
        )
    )
    if import_admission_policy_error is not None:
        return None, import_admission_policy_error
    assert import_admission_policy is not None
    _progress.phase("module_graph")
    # Module syntax facts come from this build's own backend compiler (HF-938).
    syntax_facts = operation_syntax_facts_table(
        build_syntax_facts_table(
            molt_root=prepared_build_roots.molt_root,
            backend_cargo_profile=prepared_build_config.backend_cargo_profile,
            is_wasm=is_wasm_target(target),
            codegen_backend=prepared_build_config.codegen.backend,
            rust_cpu=prepared_build_preamble.rust_cpu,
            cargo_timeout=prepared_build_config.cargo_timeout,
            cache_root=_default_molt_cache(),
            daemon_target_triple=(
                artifact_triple(resolve_artifact_target(target))
                if emit not in {"jit", "obj"}
                else None
            ),
        )
    )
    # Admit the backend compiler before discovery holds any graph state: its
    # transient allocations are then reused, not added to discovery's peak.
    syntax_facts.start()
    scan_diagnostics = _ImportScanDiagnostics() if diagnostics_enabled else None
    if diagnostics_enabled:
        phase_starts["module_graph"] = time.perf_counter()
    graph_context = None
    replayed_plan = None
    if reuse_import_graph:
        from molt.cli.module_stdlib_policy import _stdlib_allowlist
        from molt.cli.runtime_features import runtime_normal_none_intrinsics
        from molt.cli.import_graph_record import ImportGraphContext, replay_import_graph

        graph_context = ImportGraphContext(
            resolved_build_entry,
            import_admission_policy,
            target,
            prepared_build_config.target_python,
            prepared_build_config.target_sys_platform,
            stdlib_root,
            stdlib_profile,
            include_modules,
            RuntimeImportMachinery.for_build(
                target, prepared_build_config.codegen.wasm_profile
            ),
            frozenset(_stdlib_allowlist(prepared_build_config.target_python)),
            runtime_normal_none_intrinsics(target, stdlib_profile),
            scan_diagnostics=scan_diagnostics,
            syntax_facts=syntax_facts,
        )
        replayed_plan = replay_import_graph(graph_context)
    prepared_module_graph: _PreparedEntryModuleGraph | _ImportPlan | None
    if replayed_plan is not None:
        prepared_module_graph = replayed_plan
        module_reasons.update(
            {
                name: set(reasons)
                for name, reasons in replayed_plan.settled_graph.module_reasons.items()
            }
        )
    else:
        with (
            nullcontext()
            if scan_diagnostics is None
            else scan_diagnostics.graph_stage("discovery")
        ):
            prepared_module_graph, prepared_module_graph_error = (
                _prepare_entry_module_graph(
                    source_path=source_path,
                    entry_module=entry_module,
                    module_roots=module_roots,
                    stdlib_root=stdlib_root,
                    project_root=project_root,
                    entry_tree=entry_tree,
                    entry_snapshot=resolved_build_entry.entry_snapshot,
                    import_topology=resolved_build_entry.import_topology,
                    module_root_aliases=resolved_build_entry.module_root_aliases,
                    module_reasons=module_reasons,
                    diagnostics_enabled=diagnostics_enabled,
                    json_output=json_output,
                    target=target,
                    import_admission_policy=import_admission_policy,
                    target_python=prepared_build_config.target_python,
                    target_sys_platform=prepared_build_config.target_sys_platform,
                    image_scope=resolved_build_entry.image_scope,
                    stdlib_profile=stdlib_profile,
                    runtime_import_machinery=RuntimeImportMachinery.for_build(
                        target, prepared_build_config.codegen.wasm_profile
                    ),
                    include_modules=include_modules,
                    normal_none_intrinsics=(
                        None
                        if graph_context is None
                        else graph_context.normal_none_intrinsics
                    ),
                    scan_diagnostics=scan_diagnostics,
                    syntax_facts=syntax_facts,
                    stdlib_allowlist=(
                        None
                        if graph_context is None
                        else set(graph_context.stdlib_allowlist)
                    ),
                )
            )
        if prepared_module_graph_error is not None:
            return None, prepared_module_graph_error
        assert prepared_module_graph is not None
        native_artifact_plan, native_artifact_errors = (
            _resolve_external_package_native_artifact_plan(
                external_module_roots=import_admission_policy.external_roots,
                admitted_packages=import_admission_policy.admitted_external_packages,
                target=target,
                target_python=prepared_build_config.target_python,
                required_modules=(
                    set(prepared_module_graph.module_graph)
                    | set(prepared_module_graph.explicit_imports)
                    | set(prepared_module_graph.runtime_import_dispatch_roots)
                ),
            )
        )
        if native_artifact_errors:
            return None, _fail(
                "External static package native-artifact custody errors: "
                + _external_native_artifact_error_summary(native_artifact_errors),
                json_output,
                command="build",
            )
        assert native_artifact_plan is not None
        prepared_module_graph = replace(
            prepared_module_graph,
            native_artifact_plan=native_artifact_plan,
        )
    output_base = _output_base_for_entry(entry_module, source_path)
    out_dir_path = _resolve_out_dir(project_root, out_dir)
    artifacts_root, bin_root, output_root = _resolve_output_roots(
        project_root,
        out_dir_path,
        output_base,
        identity=artifacts_identity(
            project_root=project_root,
            source_path=source_path,
            target=target,
            profile=profile,
            backend=prepared_build_config.codegen.backend,
        ),
    )
    prepared_build_outputs, prepared_build_outputs_error = (
        _prepare_build_module_outputs(
            prepared_module_graph=prepared_module_graph,
            module_reasons=module_reasons,
            stdlib_root=stdlib_root,
            artifacts_root=artifacts_root,
            entry_module=entry_module,
            diagnostics_enabled=diagnostics_enabled,
            target=target,
            trusted=trusted,
            split_runtime=split_runtime,
            require_linked=require_linked,
            linked=linked,
            linked_output=linked_output,
            emit=emit,
            output=output,
            emit_ir=emit_ir,
            bin_root=bin_root,
            output_root=output_root,
            output_base=output_base,
            out_dir_path=out_dir_path,
            project_root=project_root,
        )
    )
    if prepared_build_outputs_error is not None:
        return None, _fail(prepared_build_outputs_error, json_output, command="build")
    assert prepared_build_outputs is not None
    # Materialization owns the immutable plan. Module analysis cannot schedule
    # more discovery or retain the discovery solver's working sets.
    del prepared_module_graph
    if graph_context is not None and replayed_plan is None:
        from molt.cli.import_graph_record import publish_import_graph

        publish_import_graph(prepared_build_outputs.import_plan, graph_context)
    import_plan = prepared_build_outputs.import_plan
    native_callable_conflicts = (
        import_plan.native_artifact_plan.native_callable_contract_conflicts()
    )
    if native_callable_conflicts:
        return None, _fail(
            "static native callable export contract conflicts:\n"
            + "\n".join(native_callable_conflicts),
            json_output,
            command="build",
        )
    if verbose and not json_output:
        print(f"Project root: {project_root}")
        print(f"Module roots: {', '.join(str(root) for root in module_roots)}")
        print(f"Modules discovered: {len(import_plan.module_graph)}")
    prepared_build_callbacks = _prepare_build_callbacks(
        frontend_module_timings=frontend_module_timings,
        frontend_timing_enabled=frontend_timing_enabled,
        frontend_timing_raw=frontend_timing_raw,
        frontend_timing_threshold=frontend_timing_threshold,
        json_output=json_output,
        diagnostics_enabled=diagnostics_enabled,
        diagnostics_start=diagnostics_start,
        phase_starts=phase_starts,
        module_graph=import_plan.module_graph,
        module_graph_operation_counts=import_plan.module_graph_operation_counts,
        module_graph_import_queries=(
            None
            if scan_diagnostics is None
            else scan_diagnostics.payload(import_plan.import_query_closure)
        ),
        module_graph_stage_sec=(
            None if scan_diagnostics is None else scan_diagnostics.graph_stage_sec
        ),
        module_reasons=module_reasons,
        allocation_diagnostics_enabled=allocation_diagnostics_enabled,
        frontend_parallel_details=frontend_parallel_details,
        profile=profile,
        backend_daemon_health=backend_daemon_health,
        backend_daemon_cached=backend_daemon_cached,
        backend_daemon_cache_tier=backend_daemon_cache_tier,
        backend_daemon_config_digest=backend_daemon_config_digest,
        diagnostics_path_spec=diagnostics_path_spec,
        artifacts_root=artifacts_root,
        image_scope=resolved_build_entry.image_scope,
        entry_module=entry_module,
        entry_path=source_path,
    )

    def return_after_build_diagnostics(result: int) -> int:
        return _emit_build_diagnostics_for_result(
            result,
            diagnostics_enabled=diagnostics_enabled,
            build_diagnostics_payload=(
                prepared_build_callbacks.build_diagnostics_payload
            ),
            json_output=json_output,
            verbosity=prepared_build_preamble.resolved_diagnostics_verbosity,
        )

    _progress.phase("module_analysis")
    if diagnostics_enabled:
        phase_starts["module_analysis"] = time.perf_counter()
    prepared_frontend_analysis, prepared_frontend_analysis_error = (
        _prepare_frontend_analysis(
            module_graph=dict(import_plan.module_graph),
            scan_authority=import_plan.scan_authority,
            module_graph_metadata=import_plan.module_graph_metadata,
            module_resolution_cache=import_plan.module_resolution_cache,
            entry_module=entry_module,
            json_output=json_output,
            target_python=prepared_build_config.target_python,
            dependency_known_modules=set(import_plan.known_modules),
            dependency_native_modules=import_plan.native_artifact_plan.native_module_names(),
        )
    )
    frontend_parallel_details["syntax_facts"] = syntax_facts.stats.payload()
    if prepared_frontend_analysis_error is not None:
        close_producer_host()
        return None, return_after_build_diagnostics(prepared_frontend_analysis_error)
    assert prepared_frontend_analysis is not None
    # A whole initializer consumes this compiler's admitted source revision.
    # Binary callable companions for the compatibility path are already durable.
    if not prepared_frontend_analysis.module_source_catalog.initializer_sources:
        close_producer_host()
    _progress.phase("ir_lowering")
    if diagnostics_enabled:
        phase_starts["ir_lowering"] = time.perf_counter()
    prepared_frontend_lowering_config, prepared_frontend_lowering_config_error = (
        _prepare_frontend_lowering_config(
            analysis=prepared_frontend_analysis,
            type_facts_path=type_facts_path,
            type_hint_policy=type_hint_policy,
            module_graph=import_plan.module_graph,
            source_path=source_path,
            json_output=json_output,
            warnings=warnings,
            known_modules=set(import_plan.known_modules),
            direct_call_modules=set(import_plan.direct_call_modules),
            native_callable_exports=(
                import_plan.native_artifact_plan.native_callable_exports_by_qualified_name()
            ),
            native_python_exports=(
                import_plan.native_artifact_plan.native_python_export_names()
            ),
            native_support_function_roots_by_module=(
                import_plan.native_support_function_roots_by_module
            ),
            frontend_parallel_details=frontend_parallel_details,
            frontend_phase_timeout=frontend_phase_timeout,
        )
    )
    if prepared_frontend_lowering_config_error is not None:
        close_producer_host()
        return None, return_after_build_diagnostics(
            prepared_frontend_lowering_config_error
        )
    assert prepared_frontend_lowering_config is not None
    return (
        (
            import_plan,
            prepared_build_outputs,
            prepared_frontend_analysis,
            prepared_frontend_lowering_config,
            prepared_build_callbacks.record_frontend_timing,
            prepared_build_callbacks.build_diagnostics_payload,
            prepared_build_callbacks.set_binary_image_closure_payload,
            prepared_build_callbacks.record_binary_image_analysis,
            artifacts_root,
        ),
        None,
    )


@_source_tree_fingerprint_transaction()
def _prepare_frontend_pipeline(
    *,
    prepared_build_preamble: _PreparedBuildPreamble,
    prepared_build_roots: _PreparedBuildRoots,
    prepared_build_config: _PreparedBuildConfig,
    resolved_build_entry: _ResolvedBuildEntry,
    type_hint_policy: TypeHintPolicy,
    profile: BuildProfile,
    json_output: bool,
    target: Target,
    verbose: bool,
    out_dir: str | None,
    trusted: bool,
    split_runtime: bool,
    require_linked: bool,
    linked: bool,
    linked_output: str | None,
    emit: EmitMode | None,
    output: str | None,
    emit_ir: str | None,
    type_facts_path: str | None,
    stdlib_profile: str,
    include_modules: tuple[str, ...],
    reuse_import_graph: bool = False,
) -> tuple[_PreparedFrontendPipelineBundle | None, _CliFailure | None]:
    if is_wasm_target(target) and split_runtime:
        from molt.browser_asset_closure import (
            BROWSER_WASM_ENTRY_ASSETS,
            wasm_loader_asset_closure,
        )

        # Split deployment publishes these loaders. Refuse stale generated
        # assets before module discovery, runtime Cargo or backend startup.
        # This names-only projection retains no payloads. Deployment still
        # captures its own generation later, preserving mutation custody.
        try:
            wasm_loader_asset_closure(
                prepared_build_roots.molt_root / "wasm", BROWSER_WASM_ENTRY_ASSETS
            )
        except (OSError, ValueError) as exc:
            return None, _fail(
                f"Invalid split-runtime browser asset closure: {exc}",
                json_output,
                command="build",
            )
    prepared_frontend_stage_bundle, prepared_frontend_stage_state_error = (
        _prepare_frontend_stage_state(
            prepared_build_preamble=prepared_build_preamble,
            prepared_build_roots=prepared_build_roots,
            prepared_build_config=prepared_build_config,
            resolved_build_entry=resolved_build_entry,
            json_output=json_output,
            target=target,
            verbose=verbose,
            out_dir=out_dir,
            trusted=trusted,
            split_runtime=split_runtime,
            require_linked=require_linked,
            linked=linked,
            linked_output=linked_output,
            emit=emit,
            output=output,
            emit_ir=emit_ir,
            type_facts_path=type_facts_path,
            type_hint_policy=type_hint_policy,
            profile=profile,
            stdlib_profile=stdlib_profile,
            include_modules=include_modules,
            reuse_import_graph=reuse_import_graph,
        )
    )
    if prepared_frontend_stage_state_error is not None:
        return None, prepared_frontend_stage_state_error
    assert prepared_frontend_stage_bundle is not None
    (
        import_plan,
        prepared_build_outputs,
        prepared_frontend_analysis,
        prepared_frontend_lowering_config,
        record_frontend_timing,
        build_diagnostics_payload,
        set_binary_image_closure_payload,
        record_binary_image_analysis,
        artifacts_root,
    ) = prepared_frontend_stage_bundle
    frontend_parallel_worker_timings = (
        prepared_frontend_lowering_config.frontend_parallel_worker_timings
    )

    def _record_frontend_parallel_worker_timing(
        *,
        layer_index: int,
        module_name: str,
        module_path: Path,
        mode: str,
        queue_ms: float,
        wait_ms: float,
        exec_ms: float,
        roundtrip_ms: float,
        worker_pid: int | None,
        reused_ms: float = 0.0,
    ) -> dict[str, Any]:
        item: dict[str, Any] = {
            "layer": layer_index,
            "module": module_name,
            "path": str(module_path),
            "mode": mode,
            "queue_ms": round(max(0.0, queue_ms), 6),
            "wait_ms": round(max(0.0, wait_ms), 6),
            "exec_ms": round(max(0.0, exec_ms), 6),
            "roundtrip_ms": round(max(0.0, roundtrip_ms), 6),
        }
        if reused_ms > 0.0:
            item["reused_ms"] = round(reused_ms, 6)
        if isinstance(worker_pid, int):
            item["worker_pid"] = worker_pid
        frontend_parallel_worker_timings.append(item)
        _progress.frontend_module(module_name, exec_ms / 1000.0)
        return item

    # The import plan is the reachable set (doc 60 slice 1, R1): the schedule
    # compiles exactly its modules, and nothing filters them.
    compile_module_order: list[str] = list(prepared_frontend_analysis.module_order)
    compile_module_layers: list[list[str]] = [
        list(layer) for layer in prepared_frontend_analysis.module_layers
    ]
    unscheduled = sorted(
        set(import_plan.direct_call_modules).symmetric_difference(compile_module_order)
    )
    if unscheduled:
        return None, _emit_build_diagnostics_for_result(
            _fail(
                "internal error: binary image closure plan is invalid: the module "
                "schedule and the import plan disagree on: " + ", ".join(unscheduled),
                json_output,
                command="build",
            ),
            diagnostics_enabled=prepared_build_preamble.diagnostics_enabled,
            build_diagnostics_payload=build_diagnostics_payload,
            json_output=json_output,
            verbosity=prepared_build_preamble.resolved_diagnostics_verbosity,
        )
    set_binary_image_closure_payload(import_plan.closure_payload())
    if prepared_build_preamble.diagnostics_enabled:
        # binary_image_analysis inspects a compiled binary image -- a post-lowering
        # concern. Import it lazily so this frontend driver does not pull the
        # backend onto the frontend import path.
        from molt.cli.binary_image_analysis import (
            _frontend_binary_image_analysis_payload,
        )

        binary_image_analysis_start = time.perf_counter()
        record_binary_image_analysis(
            "frontend",
            _frontend_binary_image_analysis_payload(
                import_plan=import_plan,
                frontend_analysis=prepared_frontend_analysis,
                frontend_module_costs=(
                    prepared_frontend_lowering_config.frontend_module_costs
                ),
                known_classes=prepared_frontend_lowering_config.known_classes,
                enable_phi=prepared_frontend_lowering_config.enable_phi,
                module_chunking=prepared_frontend_lowering_config.module_chunking,
                module_chunk_max_ops=(
                    prepared_frontend_lowering_config.module_chunk_max_ops
                ),
                type_facts_present=(
                    prepared_frontend_lowering_config.type_facts is not None
                ),
                compile_module_order=compile_module_order,
                compile_module_layers=compile_module_layers,
                target_python=prepared_build_config.target_python,
                include_source_details=(
                    prepared_build_preamble.resolved_diagnostics_verbosity == "full"
                ),
            ),
        )
        prepared_build_preamble.frontend_parallel_details.setdefault(
            "pipeline_stage_ms", {}
        )["binary_image_analysis"] = round(
            max(0.0, (time.perf_counter() - binary_image_analysis_start) * 1000.0),
            6,
        )
    compile_module_graph = dict(import_plan.module_graph)
    prepare_execution_start = time.perf_counter()
    (
        frontend_layer_execution_context,
        frontend_layer_runtime_hooks,
        integration_state,
    ) = _frontend_execution._prepare_frontend_execution(
        syntax_error_modules=prepared_frontend_analysis.syntax_error_modules,
        module_graph=compile_module_graph,
        module_source_catalog=prepared_frontend_analysis.module_source_catalog,
        project_root=prepared_build_roots.project_root,
        type_hint_policy=type_hint_policy,
        type_facts=prepared_frontend_lowering_config.type_facts,
        enable_phi=prepared_frontend_lowering_config.enable_phi,
        known_modules=set(import_plan.known_modules),
        direct_call_modules=set(import_plan.direct_call_modules),
        stdlib_allowlist=set(import_plan.stdlib_allowlist),
        module_functions=prepared_frontend_analysis.module_functions,
        native_callable_exports=(
            import_plan.native_artifact_plan.native_callable_exports_by_qualified_name()
        ),
        native_python_exports=(
            import_plan.native_artifact_plan.native_python_export_names()
        ),
        module_deps=prepared_frontend_analysis.module_deps,
        module_chunk_max_ops=prepared_frontend_lowering_config.module_chunk_max_ops,
        known_modules_sorted=import_plan.known_modules_sorted,
        stdlib_allowlist_sorted=import_plan.stdlib_allowlist_sorted,
        module_dep_closures=prepared_frontend_analysis.module_dep_closures,
        module_graph_metadata=prepared_frontend_lowering_config.module_graph_metadata,
        module_chunking=prepared_frontend_lowering_config.module_chunking,
        scoped_lowering_inputs=prepared_frontend_lowering_config.scoped_lowering_inputs,
        frontend_module_costs=prepared_frontend_lowering_config.frontend_module_costs,
        stdlib_like_by_module=prepared_frontend_lowering_config.stdlib_like_by_module,
        known_classes=prepared_frontend_lowering_config.known_classes,
        frontend_phase_timeout=prepared_build_config.frontend_phase_timeout,
        record_frontend_timing=record_frontend_timing,
        fail=_fail,
        json_output=json_output,
        warnings=prepared_build_preamble.warnings,
        frontend_parallel_details=prepared_build_preamble.frontend_parallel_details,
        record_frontend_parallel_worker_timing=_record_frontend_parallel_worker_timing,
        target_python=prepared_build_config.target_python,
        target_sys_platform=prepared_build_config.target_sys_platform,
        scc_serial_modules=prepared_frontend_analysis.scc_serial_modules,
    )
    prepared_build_preamble.frontend_parallel_details.setdefault(
        "pipeline_stage_ms", {}
    )["prepare_frontend_execution"] = round(
        max(0.0, (time.perf_counter() - prepare_execution_start) * 1000.0),
        6,
    )

    prepared_frontend_run_ticket = _PreparedFrontendRunTicket(
        module_order=compile_module_order,
        module_layers=compile_module_layers,
        frontend_parallel_config=(
            prepared_frontend_lowering_config.frontend_parallel_config
        ),
        frontend_parallel_layers=(
            prepared_frontend_lowering_config.frontend_parallel_layers
        ),
        frontend_parallel_worker_timings=(
            prepared_frontend_lowering_config.frontend_parallel_worker_timings
        ),
        frontend_parallel_details=prepared_build_preamble.frontend_parallel_details,
        frontend_layer_execution_context=frontend_layer_execution_context,
        frontend_layer_runtime_hooks=frontend_layer_runtime_hooks,
    )
    namespace_declarations = (
        prepared_frontend_analysis.module_source_catalog.namespace_declarations
    )
    for module, authority in import_plan.scan_authority.by_module.items():
        names = namespace_declarations.get(module)
        integration_state.module_namespace_facts[module] = ModuleNamespaceFacts(
            authority.namespace_own_names,
            authority.namespace_premise,
            authority.namespace_own_line,
            names.initializer_bindings if names is not None else frozenset(),
            names.isolate_spawn_line if names is not None else None,
            initializer_star_import=names is None or names.has_star_import,
        )
    integration_state.global_layouts = {
        module: module_global_layout(
            facts.initializer_bindings | (facts.own_names or frozenset())
        )
        for module, facts in integration_state.module_namespace_facts.items()
    }
    integration_state.module_dep_closures = (
        prepared_frontend_analysis.module_dep_closures
    )
    integration_state.module_builtins = prepared_frontend_analysis.module_builtins
    integration_state.import_redirects = import_plan.import_redirects
    return (
        _PreparedFrontendPipelineBundle(
            prepared_frontend_run_ticket=prepared_frontend_run_ticket,
            module_graph=dict(compile_module_graph),
            module_source_catalog=prepared_frontend_analysis.module_source_catalog,
            runtime_import_dispatch_roots=set(
                import_plan.runtime_import_dispatch_roots
            ),
            stdlib_allowlist=set(import_plan.stdlib_allowlist),
            spawn_enabled=import_plan.spawn_enabled,
            output_layout=prepared_build_outputs.output_layout,
            known_modules=set(import_plan.known_modules),
            module_order=tuple(compile_module_order),
            integration_state=integration_state,
            build_diagnostics_payload=build_diagnostics_payload,
            record_binary_image_analysis=record_binary_image_analysis,
            artifacts_root=artifacts_root,
            native_artifact_plan=import_plan.native_artifact_plan,
            syntax_facts=import_plan.module_resolution_cache.syntax_facts,
        ),
        None,
    )

from __future__ import annotations

from molt.compiler_analysis.python_function_kind import ModuleFunctionIndex

from molt.compiler_analysis.python_namespace_graph import PythonNamespacePremise
from molt.compiler_analysis.python_namespace_writes import PythonOwnNamespaceWrites
from molt.cli.module_graph_cache import _decode_namespace_premise_cache_identity

from molt.compiler_analysis.native_support_slice import ModuleBodySelection

import ast
import contextlib
import os
import signal
import sys
import threading
import time
from contextlib import contextmanager
from pathlib import Path
from typing import TYPE_CHECKING, Any, Collection, Mapping, Sequence, cast

from molt.source_callable_bodies import PublishedSourceFunction, SourceCallableBodies
from molt.cli.source_body_publication import (
    SourceBodyPublication,
    SourceBodyPublicationError,
)
from molt.compat import CompatibilityError
from molt.frontend import SimpleTIRGenerator
from molt.frontend.lowering.exception_lowering import MoltSyntaxError
from molt.frontend import ClassId, ClassModel
from molt.type_facts import TypeFacts

from molt.cli.build_request import TypeHintPolicy
from molt.cli.models import (
    ModuleExecutionKind,
    ModuleSourceRole,
    _FrontendModuleResultTimings,
    _ModuleGraphMetadata,
    _ScopedLoweringInputView,
    _ScopedLoweringInputs,
    _SerialFrontendLoweringContext,
    _SerialFrontendLoweringHooks,
)
from molt.cli.models import ModuleSyntaxErrorInfo
from molt.cli.module_source import (
    PythonSourceChangedError,
    _ModuleSourceCatalog,
    _ModuleSourceLease,
)
from molt.cli.module_cache import (
    _known_classes_from_payload,
    _build_scoped_known_classes_snapshot,
    _load_cached_module_lowering_result,
    _ModuleLoweringContext,
    _module_lowering_context_digest_for_module,
    _module_lowering_execution_view,
    _module_lowering_payload_issue,
    _module_worker_payload,
    _read_persisted_module_lowering,
    _write_persisted_module_lowering,
)
from molt.cli.output import CliFailure as _CliFailure
from molt.target_python import (
    TargetPythonVersion,
    _parse_source_for_target,
    _parse_target_python_version,
)

if TYPE_CHECKING:
    from molt.backend_protocol_generated import (
        ProgramInitializer,
        ProgramInitializerCallableLocations,
        ProgramInitializerPendingCallables,
    )
    from molt.cli.backend_ir_transport import BackendIrProgram
    from molt.cli.frontend_execution import _FrontendLayerExecutionContext
    from molt.cli.module_cache import _ModuleLoweringExecutionView


class _ModuleLowerError(RuntimeError):
    def __init__(self, message: str, *, timed_out: bool = False) -> None:
        super().__init__(message)
        self.timed_out = timed_out


def _syntax_error_stub_ast(info: ModuleSyntaxErrorInfo) -> ast.Module:
    def literal(value: object) -> ast.expr:
        if isinstance(value, tuple):
            return ast.Tuple(elts=[literal(item) for item in value], ctx=ast.Load())
        if value is None or type(value) is str or type(value) is int:
            return ast.Constant(value=value)
        raise TypeError("module parser exception contains a non-literal argument")

    error = MoltSyntaxError(
        info.exception_name,
        [literal(value) for value in info.args],
        [(name, literal(value)) for name, value in info.attribute_overrides],
    )
    module = ast.Module(body=[ast.Raise(exc=error, cause=None)], type_ignores=[])
    return ast.fix_missing_locations(module)


def _frontend_lower_module_worker(payload: dict[str, Any]) -> dict[str, Any]:
    body_selection = ModuleBodySelection.from_payload(payload.get("body_selection"))
    worker_started_ns = time.time_ns()
    worker_pid = os.getpid()
    module_name = str(payload["module_name"])
    module_path = str(payload["module_path"])
    logical_source_path = str(payload.get("logical_source_path") or module_path)
    try:
        source_lease = _ModuleSourceLease.from_worker_payload(
            payload.get("source_lease")
        )
        source_lease.validate_path(Path(module_path))
        source = source_lease.read()
    except (OSError, UnicodeDecodeError, SyntaxError, ValueError) as exc:
        worker_finished_ns = time.time_ns()
        return {
            "ok": False,
            "error": f"Failed to read module {module_path}: {exc}",
            "timings": {
                "visit_s": 0.0,
                "lower_s": 0.0,
                "total_s": 0.0,
            },
            "worker": {
                "pid": worker_pid,
                "started_ns": worker_started_ns,
                "finished_ns": worker_finished_ns,
            },
        }
    type_hint_policy = cast(TypeHintPolicy, payload["type_hint_policy"])
    module_execution_kind = cast(ModuleExecutionKind, payload["module_execution_kind"])
    module_source_role = cast(ModuleSourceRole, payload["module_source_role"])
    namespace_premise = _decode_namespace_premise_cache_identity(
        payload["namespace_premise"]
    )
    enable_phi = bool(payload["enable_phi"])
    known_modules = set(cast(list[str], payload["known_modules"]))
    direct_call_modules = set(cast(list[str], payload["direct_call_modules"]))
    known_classes = _known_classes_from_payload(payload["known_classes"])
    stdlib_allowlist = set(cast(list[str], payload["stdlib_allowlist"]))
    module_functions = cast(ModuleFunctionIndex, payload["module_functions"])
    native_callable_exports = cast(
        dict[str, dict[str, Any]], payload.get("native_callable_exports", {})
    )
    native_python_exports = set(
        cast(list[str], payload.get("native_python_exports", []))
    )
    module_chunking = bool(payload["module_chunking"])
    module_chunk_max_ops = int(payload["module_chunk_max_ops"])
    target_sys_platform = cast(str | None, payload.get("target_sys_platform"))
    target_python = _parse_target_python_version(
        cast(str | None, payload.get("target_python"))
    )
    frontend_phase_timeout_raw = payload.get("frontend_phase_timeout")
    frontend_phase_timeout = (
        float(frontend_phase_timeout_raw)
        if frontend_phase_timeout_raw is not None
        else None
    )
    module_frontend_start = time.perf_counter()
    visit_s = 0.0
    lower_s = 0.0
    try:
        tree = _parse_source_for_target(
            source,
            filename=logical_source_path,
            target_python=target_python,
        )
    except SyntaxError as exc:
        worker_finished_ns = time.time_ns()
        return {
            "ok": False,
            "error": f"Syntax error in {module_path}: {exc}",
            "timings": {
                "visit_s": visit_s,
                "lower_s": lower_s,
                "total_s": time.perf_counter() - module_frontend_start,
            },
            "worker": {
                "pid": worker_pid,
                "started_ns": worker_started_ns,
                "finished_ns": worker_finished_ns,
            },
        }
    publication = payload.get("source_body_publication")
    source_callable_bodies = None
    source_body_error = False
    if isinstance(publication, SourceBodyPublication):
        try:
            source_callable_bodies = publication.read(
                source_lease, target_python.feature_version[1]
            )
        except SourceBodyPublicationError:
            source_body_error = True
    gen = SimpleTIRGenerator(
        source_callable_bodies=source_callable_bodies,
        type_hint_policy=type_hint_policy,
        source_path=logical_source_path,
        module_name=module_name,
        module_execution_kind=module_execution_kind,
        module_source_role=module_source_role,
        namespace_premise=namespace_premise,
        binding_namespace_view=_decode_namespace_premise_cache_identity(
            payload.get("binding_namespace_view")
        ),
        namespace_own_writes=PythonOwnNamespaceWrites.decode(
            payload.get("namespace_own_writes")
        ),
        enable_phi=enable_phi,
        known_modules=known_modules,
        direct_call_modules=direct_call_modules,
        known_classes=known_classes,
        stdlib_allowlist=stdlib_allowlist,
        module_functions=module_functions,
        native_callable_exports=native_callable_exports,
        native_python_exports=native_python_exports,
        module_body_selection=body_selection,
        target_python=target_python.feature_version,
        target_sys_platform=target_sys_platform,
        module_chunking=module_chunking,
        module_chunk_max_ops=module_chunk_max_ops,
    )
    try:
        visit_start = time.perf_counter()
        with _phase_timeout(
            frontend_phase_timeout,
            phase_name=f"frontend visit ({module_name})",
        ):
            gen.visit(tree)
        visit_s = time.perf_counter() - visit_start
        lower_start = time.perf_counter()
        with _phase_timeout(
            frontend_phase_timeout,
            phase_name=f"frontend IR lowering ({module_name})",
        ):
            ir = gen.to_json(scope="module", publish_source_frames=True)
        lower_s = time.perf_counter() - lower_start
    except (CompatibilityError, TimeoutError) as exc:
        worker_finished_ns = time.time_ns()
        return {
            "ok": False,
            "error": str(exc),
            "timed_out": isinstance(exc, TimeoutError),
            "timings": {
                "visit_s": visit_s,
                "lower_s": lower_s,
                "total_s": time.perf_counter() - module_frontend_start,
            },
            "worker": {
                "pid": worker_pid,
                "started_ns": worker_started_ns,
                "finished_ns": worker_finished_ns,
            },
        }
    issue = _module_lowering_payload_issue(module_name, ir["functions"])
    if issue is not None:
        worker_finished_ns = time.time_ns()
        return {
            "ok": False,
            "error": f"Invalid lowered module {module_name}: {issue}",
            "timings": {
                "visit_s": visit_s,
                "lower_s": lower_s,
                "total_s": time.perf_counter() - module_frontend_start,
            },
            "worker": {
                "pid": worker_pid,
                "started_ns": worker_started_ns,
                "finished_ns": worker_finished_ns,
            },
        }
    worker_finished_ns = time.time_ns()
    return {
        "ok": True,
        "source_body_error": source_body_error,
        **_module_frontend_payload(
            gen,
            ir,
            source_sha256=source_lease.source_sha256,
            source_body_error=source_body_error,
            visit_s=visit_s,
            lower_s=lower_s,
            total_s=time.perf_counter() - module_frontend_start,
        ),
        "worker": {
            "pid": worker_pid,
            "started_ns": worker_started_ns,
            "finished_ns": worker_finished_ns,
        },
    }


def _module_frontend_payload(
    gen: SimpleTIRGenerator,
    ir: dict[str, Any],
    *,
    source_sha256: str,
    source_body_error: bool = False,
    visit_s: float,
    lower_s: float,
    total_s: float,
) -> dict[str, Any]:
    counts = {
        "cold_modules": 1,
        "python_bodies": 0,
        "python_ops": 0,
        "rust_bodies": 0,
        "rust_ops": 0,
    }
    if source_body_error:
        counts["carrier/corrupt"] = 1
    for body in ir["functions"]:
        owner = gen.funcs_map.get(body["name"])
        if owner is not None and "source_callable_body" in owner:
            counts["rust_bodies"] += 1
            counts["rust_ops"] += (
                body.facts.op_count
                if isinstance(body, PublishedSourceFunction) and body.opaque
                else len(body["ops"])
            )
            if isinstance(body, PublishedSourceFunction) and body.opaque:
                counts["rust_wire_ops"] = (
                    counts.get("rust_wire_ops", 0) + body.facts.op_count
                )
        else:
            counts["python_bodies"] += 1
            counts["python_ops"] += len(body["ops"])
    for decision, number in gen.source_callable_decisions.items():
        counts[f"decision/{decision.value}"] = number
    return {
        "source_sha256": source_sha256,
        "source_lowering_counts": counts,
        "body_selection": gen.module_body_selection.payload(),
        "functions": ir["functions"],
        "function_metadata": ir["function_metadata"],
        "function_digest_seeds": (),
        "func_code_ids": ir["code_slots"],
        "local_classes": gen.local_class_models(),
        "timings": {
            "visit_s": visit_s,
            "lower_s": lower_s,
            "total_s": total_s,
        },
    }


def _module_frontend_generator(
    *,
    module_name: str,
    logical_source_path: str,
    module_execution_kind: ModuleExecutionKind,
    module_source_role: ModuleSourceRole,
    namespace_premise: PythonNamespacePremise | None,
    type_hint_policy: TypeHintPolicy,
    enable_phi: bool,
    stdlib_allowlist: Collection[str],
    module_chunking: bool,
    module_chunk_max_ops: int,
    target_python: TargetPythonVersion,
    target_sys_platform: str | None,
    scoped_inputs: _ScopedLoweringInputView,
    scoped_known_classes: dict[ClassId, ClassModel],
    binding_namespace_view: PythonNamespacePremise | None = None,
    namespace_own_writes: PythonOwnNamespaceWrites | None = None,
    source_callable_bodies: SourceCallableBodies | None = None,
    initialize_module: bool = True,
) -> SimpleTIRGenerator:
    return SimpleTIRGenerator(
        source_callable_bodies=source_callable_bodies,
        type_hint_policy=type_hint_policy,
        source_path=logical_source_path,
        type_facts=scoped_inputs.type_facts,
        module_name=module_name,
        module_execution_kind=module_execution_kind,
        module_source_role=module_source_role,
        namespace_premise=namespace_premise,
        binding_namespace_view=binding_namespace_view,
        namespace_own_writes=namespace_own_writes,
        enable_phi=enable_phi,
        known_modules=set(scoped_inputs.known_modules_set),
        direct_call_modules=set(scoped_inputs.direct_call_modules_set),
        known_classes=scoped_known_classes,
        stdlib_allowlist=set(stdlib_allowlist),
        module_functions=scoped_inputs.module_functions,
        native_callable_exports=scoped_inputs.native_callable_exports,
        native_python_exports=set(scoped_inputs.native_python_exports_set),
        module_body_selection=scoped_inputs.body_selection,
        target_python=target_python.feature_version,
        target_sys_platform=target_sys_platform,
        module_chunking=module_chunking,
        module_chunk_max_ops=module_chunk_max_ops,
        initialize_module=initialize_module,
    )


def _frontend_lowering_view(
    execution: _SerialFrontendLoweringContext | _FrontendLayerExecutionContext,
    module_name: str,
) -> _ModuleLoweringExecutionView:
    return _module_lowering_execution_view(
        module_name,
        module_graph_metadata=execution.module_graph_metadata,
        module_deps=execution.module_deps,
        known_modules=execution.known_modules,
        direct_call_modules=execution.direct_call_modules,
        module_functions=execution.module_functions,
        native_callable_exports=execution.native_callable_exports,
        native_python_exports=execution.native_python_exports,
        type_facts=execution.type_facts,
        known_classes_snapshot=execution.known_classes,
        module_dep_closures=execution.module_dep_closures,
        scoped_lowering_inputs=execution.scoped_lowering_inputs,
        known_modules_sorted=execution.known_modules_sorted,
        source_modules=execution.source_modules,
    )


def _lower_issued_class_bodies(
    request: ProgramInitializer,
    pending: ProgramInitializerPendingCallables,
    execution: _FrontendLayerExecutionContext,
) -> (
    tuple[
        BackendIrProgram,
        tuple[ProgramInitializerCallableLocations, ...],
        _FrontendModuleResultTimings,
    ]
    | None
):
    """Supply executable operations for exact code owners already issued by Rust."""
    from molt.backend_protocol_generated import (
        ProgramInitializerCallableLocations,
        ProgramInitializerTaskLocal,
    )
    from molt.cli.backend_ir_transport import BackendIrProgram
    from molt.cli.cache_keys import FunctionDigests
    from molt.cli.function_records import (
        FunctionWireSeed,
        encode_function_body,
        function_body_digest,
    )
    from molt.cli.syntax_facts import text_key
    from molt.compiler_analysis.python_function_kind import FunctionKind
    from molt.compiler_analysis.python_lexical_scope import PythonCellStoragePlan
    from molt.compiler_analysis.python_source_keys import python_node_source_key
    from molt.frontend._types import (
        GEN_CONTROL_SIZE,
        CodeSlotDeclaration,
        _MOLT_CLOSURE_PARAM,
    )
    from molt.frontend.lowering.function_lifecycle import (
        direct_callable_scope,
        emit_direct_method_body,
        emit_stateful_callable_body,
    )
    from molt.frontend.sema import stateful_function_frame_plan
    from molt.python_canonical_ast import canonical_python_method

    started = time.perf_counter()
    context = request.context
    module = context.module
    source = execution.module_source_catalog.leases[module]
    try:
        text = source.read()
    except PythonSourceChangedError as error:
        raise SourceBodyPublicationError(str(error)) from error
    if text_key(text) != request.source.key:
        raise SourceBodyPublicationError("callable body source lost its exact revision")
    try:
        tree = _parse_source_for_target(
            text, filename=context.filename, target_python=execution.target_python
        )
    except SyntaxError:
        return None
    slots = {
        (
            slot.source.line,
            slot.source.col,
            slot.source.end_line,
            slot.source.end_col,
            slot.source.kind,
        ): slot
        for slot in pending.slots
    }
    if not slots or len(slots) != len(pending.slots):
        raise SourceBodyPublicationError("ambiguous pending callable source owners")
    methods = {
        key: node
        for node in ast.walk(tree)
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef))
        and (key := python_node_source_key(node)) in slots
    }
    if methods.keys() != slots.keys():
        raise SourceBodyPublicationError(
            "callable body source lost a Rust-issued method"
        )
    view = _frontend_lowering_view(execution, module)
    gen = _module_frontend_generator(
        module_name=module,
        logical_source_path=context.filename,
        module_execution_kind=view.metadata.module_execution_kind,
        module_source_role=view.metadata.module_source_role,
        namespace_premise=view.metadata.namespace_premise,
        type_hint_policy=execution.type_hint_policy,
        enable_phi=execution.enable_phi,
        stdlib_allowlist=execution.stdlib_allowlist,
        module_chunking=False,
        module_chunk_max_ops=0,
        target_python=execution.target_python,
        target_sys_platform=execution.target_sys_platform,
        scoped_inputs=view.scoped_inputs,
        scoped_known_classes=view.scoped_known_classes,
        initialize_module=False,
    )
    gen._module_import_names = frozenset(pending.module_import_names)
    declarations = {}
    tasks: dict[str, tuple[ProgramInitializerTaskLocal, ...]] = {}
    visit_started = time.perf_counter()
    try:
        for key, slot in slots.items():
            node = methods[key]
            canonical_python_method(node, slot.class_name)
            gen._emit_finally_transfer_warnings(node)
            gen._reserve_source_identifiers(node)
            if slot.cells:
                return None
            parameters = list(slot.parameters)
            has_closure = bool(slot.free)
            if has_closure and slot.execution == "sync":
                if not parameters or parameters.pop(0) != _MOLT_CLOSURE_PARAM:
                    raise SourceBodyPublicationError(
                        "issued closure operand has invalid custody"
                    )
            elif _MOLT_CLOSURE_PARAM in parameters:
                raise SourceBodyPublicationError("issued without a closure cell")
            code_slots = CodeSlotDeclaration(
                parameters=slot.locals[: len(parameters)],
                varnames=slot.locals,
                cellvars=slot.cells,
                freevars=slot.free,
            )
            argument_nodes = {
                arg.arg: arg
                for arg in ast.iter_child_nodes(node.args)
                if isinstance(arg, ast.arg)
            }
            if argument_nodes.keys() != set(parameters):
                raise SourceBodyPublicationError(
                    "issued parameters disagree with the body syntax"
                )
            execution_kind = FunctionKind(slot.execution)
            if execution_kind != FunctionKind.SYNC:
                frame = stateful_function_frame_plan(
                    kind=execution_kind,
                    poll_symbol=slot.symbol,
                    param_count=len(parameters),
                    has_closure=has_closure,
                    gen_control_size=GEN_CONTROL_SIZE,
                )
                private_cells = gen._collect_comp_walrus_cell_names(
                    node.body,
                    global_decls=gen._collect_global_decls(node.body),
                    nonlocal_decls=gen._collect_nonlocal_decls(node.body),
                )
                _, layout = emit_stateful_callable_body(
                    gen,
                    node,
                    frame,
                    qualname=slot.qualname,
                    arguments=[argument_nodes[name] for name in parameters],
                    cell_plan=PythonCellStoragePlan(
                        (), tuple(sorted(private_cells)), ()
                    ),
                    free_vars=list(slot.free),
                    free_var_hints={},
                    inherit_free_var_imports=False,
                )
                tasks[slot.symbol] = tuple(
                    ProgramInitializerTaskLocal(
                        name=local.name,
                        offset=local.offset,
                        cell=local.cell if local.cell >= 0 else None,
                    )
                    for local in layout.slots
                )
                declarations[slot.symbol] = slot.first_line
                continue
            if not isinstance(node, ast.FunctionDef):
                raise SourceBodyPublicationError(
                    "synchronous slot names an async method"
                )
            with direct_callable_scope(
                gen,
                node,
                symbol=slot.symbol,
                type_facts_name=slot.qualname,
                parameters=parameters,
                code_slots=code_slots,
                free_var_hints={},
                inherit_free_var_imports=False,
            ):
                for name in parameters:
                    argument = argument_nodes[name]
                    hint = (
                        gen._bind_parameter_hint(argument, node.args)
                        if gen._hints_enabled()
                        else None
                    )
                    value = gen._parameter_value(name, type_hint=hint or "Unknown")
                    if hint is not None:
                        gen._apply_hint_to_value(name, value, hint)
                    gen.locals[name] = value
                emit_direct_method_body(gen, node, parameters, slot.qualname)
            declarations[slot.symbol] = slot.first_line
    except CompatibilityError:
        return None
    lower_started = time.perf_counter()
    ir = gen.to_json(scope="module", external_code_declarations=declarations)
    tables = ir.pop("external_code_locations")
    seeds = []
    for function in ir["functions"]:
        encoded = encode_function_body(function)
        seeds.append(
            FunctionWireSeed(
                function=function, digest=function_body_digest(encoded), encoded=encoded
            )
        )
    program = BackendIrProgram(ir, FunctionDigests(seeds))
    finished = time.perf_counter()
    return (
        program,
        tuple(
            ProgramInitializerCallableLocations(
                source=slot.source,
                table=tuple(tables[slot.symbol]),
                task_locals=tasks.get(slot.symbol),
            )
            for slot in pending.slots
        ),
        _FrontendModuleResultTimings(
            visit_s=lower_started - visit_started,
            lower_s=finished - lower_started,
            total_s=finished - started,
        ),
    )


def _resolve_tree_for_serial_frontend_module(
    module_name: str,
    module_path: Path,
    *,
    lowering_context: _SerialFrontendLoweringContext,
    logical_source_path: str,
) -> ast.AST:
    source_lease = lowering_context.module_source_catalog.lease_for(
        module_name, module_path
    )
    if module_name in lowering_context.syntax_error_modules:
        try:
            source_lease.validate()
        except PythonSourceChangedError as exc:
            raise _ModuleLowerError(str(exc)) from exc
        return _syntax_error_stub_ast(
            lowering_context.syntax_error_modules[module_name]
        )
    try:
        source = lowering_context.module_source_catalog.read_source(
            module_name,
            module_path,
        )
    except (SyntaxError, UnicodeDecodeError) as exc:
        raise _ModuleLowerError(f"Syntax error in {module_path}: {exc}") from exc
    except OSError as exc:
        raise _ModuleLowerError(f"Failed to read module {module_path}: {exc}") from exc
    except PythonSourceChangedError as exc:
        raise _ModuleLowerError(str(exc)) from exc
    try:
        # Lowering rewrites AST nodes; discovery/analysis cache entries are
        # read-only. Match the parallel worker's independently owned parse.
        return _parse_source_for_target(
            source,
            filename=logical_source_path,
            target_python=lowering_context.target_python,
        )
    except SyntaxError as exc:
        raise _ModuleLowerError(f"Syntax error in {module_path}: {exc}") from exc


def _lower_module_serial_with_context(
    module_name: str,
    module_path: Path,
    *,
    lowering_context: _SerialFrontendLoweringContext,
) -> tuple[dict[str, Any], float, float, float, bool, float]:
    source_lease = lowering_context.module_source_catalog.lease_for(
        module_name, module_path
    )
    execution_view = _frontend_lowering_view(lowering_context, module_name)
    metadata_view = execution_view.metadata
    scoped_inputs = execution_view.scoped_inputs
    logical_source_path = metadata_view.logical_source_path
    is_package = metadata_view.is_package
    module_execution_kind = metadata_view.module_execution_kind
    module_source_role = metadata_view.module_source_role
    namespace_premise = metadata_view.namespace_premise
    scoped_known_classes = execution_view.scoped_known_classes
    binding_namespace_view = (
        lowering_context.module_source_catalog.binding_namespace_view(
            module_name, namespace_premise
        )
    )
    namespace_own_writes = lowering_context.module_source_catalog.own_namespace_writes(
        module_name
    )
    publication = (
        lowering_context.module_source_catalog.source_body_publications.get(module_name)
        if lowering_context.frontend_phase_timeout is None
        else None
    )
    context_digest: _ModuleLoweringContext | None = None
    if lowering_context.project_root is not None:
        context_digest = _module_lowering_context_digest_for_module(
            module_name,
            module_path,
            source_lease=source_lease,
            logical_source_path=logical_source_path,
            module_execution_kind=module_execution_kind,
            module_source_role=module_source_role,
            namespace_premise=namespace_premise,
            known_classes_snapshot=lowering_context.known_classes,
            type_hint_policy=lowering_context.type_hint_policy,
            type_facts=lowering_context.type_facts,
            enable_phi=lowering_context.enable_phi,
            known_modules=lowering_context.known_modules,
            direct_call_modules=lowering_context.direct_call_modules,
            stdlib_allowlist=lowering_context.stdlib_allowlist,
            module_functions=lowering_context.module_functions,
            native_callable_exports=lowering_context.native_callable_exports,
            native_python_exports=lowering_context.native_python_exports,
            module_deps=lowering_context.module_deps,
            module_chunking=lowering_context.module_chunking,
            module_chunk_max_ops=lowering_context.module_chunk_max_ops,
            known_modules_sorted=lowering_context.known_modules_sorted,
            stdlib_allowlist_sorted=lowering_context.stdlib_allowlist_sorted,
            module_dep_closures=lowering_context.module_dep_closures,
            scoped_lowering_inputs=lowering_context.scoped_lowering_inputs,
            scoped_inputs=scoped_inputs,
            source_modules=lowering_context.source_modules,
            scoped_known_classes=scoped_known_classes,
            is_package=is_package,
            target_python=lowering_context.target_python,
            target_sys_platform=lowering_context.target_sys_platform,
            binding_namespace_view=binding_namespace_view,
            namespace_own_writes=namespace_own_writes,
            source_body_producer=(
                publication.producer_fingerprint if publication is not None else None
            ),
        )
        if context_digest is not None:
            cached_payload = _read_persisted_module_lowering(
                module_path,
                source_lease=source_lease,
                module_name=module_name,
                context_digest=context_digest,
                body_selection=scoped_inputs.body_selection,
                known_modules=lowering_context.known_modules,
            )
            if cached_payload is not None:
                cached_payload["source_sha256"] = source_lease.source_sha256
                cached_timings = cast(
                    Mapping[str, Any], cached_payload.get("timings", {})
                )
                reused_s = float(cached_timings.get("total_s", 0.0))
                return cached_payload, 0.0, 0.0, 0.0, True, reused_s

    tree = _resolve_tree_for_serial_frontend_module(
        module_name,
        module_path,
        lowering_context=lowering_context,
        logical_source_path=logical_source_path,
    )
    source_callable_bodies = None
    source_body_error = False
    if publication is not None:
        try:
            source_callable_bodies = publication.read(
                source_lease, lowering_context.target_python.feature_version[1]
            )
        except SourceBodyPublicationError:
            source_body_error = True
    gen = _module_frontend_generator(
        source_callable_bodies=source_callable_bodies,
        module_name=module_name,
        logical_source_path=logical_source_path,
        module_execution_kind=module_execution_kind,
        module_source_role=module_source_role,
        namespace_premise=namespace_premise,
        binding_namespace_view=binding_namespace_view,
        namespace_own_writes=namespace_own_writes,
        type_hint_policy=lowering_context.type_hint_policy,
        enable_phi=lowering_context.enable_phi,
        stdlib_allowlist=lowering_context.stdlib_allowlist,
        module_chunking=lowering_context.module_chunking,
        module_chunk_max_ops=lowering_context.module_chunk_max_ops,
        target_python=lowering_context.target_python,
        target_sys_platform=lowering_context.target_sys_platform,
        scoped_inputs=scoped_inputs,
        scoped_known_classes=scoped_known_classes,
    )
    module_frontend_start = time.perf_counter()
    visit_s = 0.0
    lower_s = 0.0
    try:
        visit_start = time.perf_counter()
        # Increase recursion limit for deeply nested ASTs (e.g., networkx large
        # dict/list literals).  Restore the original limit afterward to maintain
        # safety guarantees for the rest of the pipeline.
        _prev_recursion_limit = sys.getrecursionlimit()
        if _prev_recursion_limit < 8000:
            sys.setrecursionlimit(8000)
        with _phase_timeout(
            lowering_context.frontend_phase_timeout,
            phase_name=f"frontend visit ({module_name})",
        ):
            gen.visit(tree)
        sys.setrecursionlimit(_prev_recursion_limit)
        visit_s = time.perf_counter() - visit_start
        lower_start = time.perf_counter()
        with _phase_timeout(
            lowering_context.frontend_phase_timeout,
            phase_name=f"frontend IR lowering ({module_name})",
        ):
            ir = gen.to_json(scope="module", publish_source_frames=True)
        lower_s = time.perf_counter() - lower_start
    except TimeoutError as exc:
        raise _ModuleLowerError(str(exc), timed_out=True) from exc
    except CompatibilityError as exc:
        raise _ModuleLowerError(str(exc)) from exc
    except NotImplementedError as exc:
        raise _ModuleLowerError(f"NotImplementedError in {module_name}: {exc}") from exc
    except SyntaxError as exc:
        # Format SyntaxError to match CPython's compile-time output exactly.
        # We manually format because traceback.format_exception_only produces
        # slightly different caret counts when text is set vs None.
        parts: list[str] = []
        fname = exc.filename or (str(module_path) if module_path else "<unknown>")
        parts.append(f'  File "{fname}", line {exc.lineno}')
        if exc.text:
            raw = exc.text.rstrip("\n")
            stripped = raw.lstrip()
            indent_removed = len(raw) - len(stripped)
            parts.append(f"    {stripped}")
            if exc.offset and exc.end_offset:
                adj_start = max(0, exc.offset - 1 - indent_removed)
                adj_end = max(adj_start, exc.end_offset - 1 - indent_removed)
                parts.append(" " * (adj_start + 4) + "^" * max(1, adj_end - adj_start))
        parts.append(f"SyntaxError: {exc.msg}")
        raise _ModuleLowerError("\n".join(parts)) from exc
    total_s = time.perf_counter() - module_frontend_start
    payload = _module_frontend_payload(
        gen,
        ir,
        source_sha256=source_lease.source_sha256,
        source_body_error=source_body_error,
        visit_s=visit_s,
        lower_s=lower_s,
        total_s=total_s,
    )
    issue = _module_lowering_payload_issue(module_name, payload["functions"])
    if issue is not None:
        raise _ModuleLowerError(f"Invalid lowered module {module_name}: {issue}")
    if (
        lowering_context.project_root is not None
        and context_digest is not None
        and not source_body_error
    ):
        with contextlib.suppress(OSError):
            payload["function_digest_seeds"] = _write_persisted_module_lowering(
                module_path,
                module_name=module_name,
                source_lease=source_lease,
                context_digest=context_digest,
                result=payload,
            )
    if context_digest is not None:
        payload["lowering_context"] = context_digest
    return payload, visit_s, lower_s, total_s, False, 0.0


def _run_serial_frontend_lower_with_context(
    module_name: str,
    module_path: Path,
    *,
    lowering_context: _SerialFrontendLoweringContext,
    lowering_hooks: _SerialFrontendLoweringHooks,
) -> tuple[
    dict[str, Any] | None, _FrontendModuleResultTimings | None, _CliFailure | None
]:
    try:
        result, visit_s, lower_s, total_s, cache_hit, reused_s = (
            _lower_module_serial_with_context(
                module_name,
                module_path,
                lowering_context=lowering_context,
            )
        )
    except (_ModuleLowerError, PythonSourceChangedError) as exc:
        lowering_hooks.record_frontend_timing(
            module_name=module_name,
            module_path=module_path,
            visit_s=0.0,
            lower_s=0.0,
            total_s=0.0,
            timed_out=isinstance(exc, _ModuleLowerError) and exc.timed_out,
            detail=str(exc),
        )
        return (
            None,
            None,
            lowering_hooks.fail(str(exc), lowering_hooks.json_output, command="build"),
        )
    result_timings = _FrontendModuleResultTimings(
        visit_s=visit_s,
        lower_s=lower_s,
        total_s=total_s,
        cache_hit=cache_hit,
        reused_s=reused_s,
    )
    lowering_hooks.record_frontend_timing(
        module_name=module_name,
        module_path=module_path,
        visit_s=result_timings.visit_s,
        lower_s=result_timings.lower_s,
        total_s=result_timings.total_s,
    )
    return result, result_timings, None


def _prepare_frontend_parallel_batch(
    batch: Sequence[str],
    *,
    module_graph: Mapping[str, Path],
    module_source_catalog: _ModuleSourceCatalog,
    project_root: Path | None,
    known_classes_snapshot: dict[ClassId, ClassModel],
    type_hint_policy: TypeHintPolicy,
    type_facts: TypeFacts | None,
    enable_phi: bool,
    known_modules: Collection[str],
    direct_call_modules: Collection[str] | None = None,
    stdlib_allowlist: Collection[str],
    module_functions: ModuleFunctionIndex,
    native_callable_exports: Mapping[str, Mapping[str, Any]] | None = None,
    native_python_exports: Collection[str] = (),
    module_deps: dict[str, set[str]],
    module_chunk_max_ops: int,
    known_modules_sorted: tuple[str, ...],
    stdlib_allowlist_sorted: tuple[str, ...],
    module_dep_closures: dict[str, frozenset[str]],
    module_graph_metadata: _ModuleGraphMetadata,
    module_chunking: bool,
    scoped_lowering_inputs: _ScopedLoweringInputs | None = None,
    scoped_known_classes_by_module: Mapping[str, dict[ClassId, ClassModel]]
    | None = None,
    target_python: TargetPythonVersion,
    target_sys_platform: str | None,
    frontend_phase_timeout: float | None = None,
) -> tuple[
    dict[str, dict[str, Any]],
    list[tuple[str, dict[str, Any]]],
    dict[str, _ModuleLoweringContext],
]:
    cached_results: dict[str, dict[str, Any]] = {}
    worker_payloads: list[tuple[str, dict[str, Any]]] = []
    context_digest_by_module: dict[str, _ModuleLoweringContext] = {}
    stdlib_allowlist_payload = list(stdlib_allowlist_sorted)
    if scoped_known_classes_by_module is None:
        scoped_known_classes_by_module = _build_scoped_known_classes_snapshot(
            batch,
            module_deps=module_deps,
            module_dep_closures=module_dep_closures,
            known_classes_snapshot=known_classes_snapshot,
        )
    for module_name in batch:
        module_path = module_graph[module_name]
        source_lease = module_source_catalog.lease_for(module_name, module_path)
        publication = (
            module_source_catalog.source_body_publications.get(module_name)
            if frontend_phase_timeout is None
            else None
        )
        source_body_producer = (
            publication.producer_fingerprint if publication is not None else None
        )
        execution_view = _module_lowering_execution_view(
            module_name,
            module_graph_metadata=module_graph_metadata,
            module_deps=module_deps,
            known_modules=known_modules,
            direct_call_modules=direct_call_modules,
            module_functions=module_functions,
            native_callable_exports=native_callable_exports,
            native_python_exports=native_python_exports,
            type_facts=type_facts,
            known_classes_snapshot=known_classes_snapshot,
            module_dep_closures=module_dep_closures,
            scoped_lowering_inputs=scoped_lowering_inputs,
            known_modules_sorted=known_modules_sorted,
            scoped_known_classes_by_module=scoped_known_classes_by_module,
            source_modules=module_graph,
        )
        metadata_view = execution_view.metadata
        scoped_inputs = execution_view.scoped_inputs
        logical_source_path = metadata_view.logical_source_path
        module_execution_kind = metadata_view.module_execution_kind
        module_source_role = metadata_view.module_source_role
        namespace_premise = metadata_view.namespace_premise
        binding_namespace_view = module_source_catalog.binding_namespace_view(
            module_name, namespace_premise
        )
        namespace_own_writes = module_source_catalog.own_namespace_writes(module_name)
        is_package = metadata_view.is_package
        scoped_known_classes = execution_view.scoped_known_classes
        if project_root is not None:
            context_digest = _module_lowering_context_digest_for_module(
                module_name,
                module_path,
                source_lease=source_lease,
                logical_source_path=logical_source_path,
                module_execution_kind=module_execution_kind,
                module_source_role=module_source_role,
                namespace_premise=namespace_premise,
                known_classes_snapshot=known_classes_snapshot,
                type_hint_policy=type_hint_policy,
                type_facts=type_facts,
                enable_phi=enable_phi,
                known_modules=known_modules,
                direct_call_modules=direct_call_modules,
                stdlib_allowlist=stdlib_allowlist,
                module_functions=module_functions,
                native_callable_exports=native_callable_exports,
                native_python_exports=native_python_exports,
                module_deps=module_deps,
                module_chunking=module_chunking,
                module_chunk_max_ops=module_chunk_max_ops,
                known_modules_sorted=known_modules_sorted,
                stdlib_allowlist_sorted=stdlib_allowlist_sorted,
                module_dep_closures=module_dep_closures,
                scoped_lowering_inputs=scoped_lowering_inputs,
                scoped_inputs=scoped_inputs,
                source_modules=module_graph,
                scoped_known_classes_by_module=scoped_known_classes_by_module,
                scoped_known_classes=scoped_known_classes,
                is_package=is_package,
                target_python=target_python,
                target_sys_platform=target_sys_platform,
                binding_namespace_view=binding_namespace_view,
                namespace_own_writes=namespace_own_writes,
                source_body_producer=source_body_producer,
            )
            if context_digest is not None:
                context_digest_by_module[module_name] = context_digest
        cached_result = _load_cached_module_lowering_result(
            project_root,
            module_name,
            module_path,
            source_lease=source_lease,
            logical_source_path=logical_source_path,
            module_execution_kind=module_execution_kind,
            module_source_role=module_source_role,
            namespace_premise=namespace_premise,
            is_package=is_package,
            known_classes_snapshot=known_classes_snapshot,
            type_hint_policy=type_hint_policy,
            type_facts=type_facts,
            enable_phi=enable_phi,
            known_modules=known_modules,
            direct_call_modules=direct_call_modules,
            stdlib_allowlist=stdlib_allowlist,
            module_functions=module_functions,
            native_callable_exports=native_callable_exports,
            native_python_exports=native_python_exports,
            module_deps=module_deps,
            module_chunking=module_chunking,
            module_chunk_max_ops=module_chunk_max_ops,
            known_modules_sorted=known_modules_sorted,
            stdlib_allowlist_sorted=stdlib_allowlist_sorted,
            module_dep_closures=module_dep_closures,
            scoped_lowering_inputs=scoped_lowering_inputs,
            scoped_inputs=scoped_inputs,
            source_modules=module_graph,
            scoped_known_classes_by_module=scoped_known_classes_by_module,
            scoped_known_classes=scoped_known_classes,
            context_digest=context_digest_by_module.get(module_name),
            target_python=target_python,
            target_sys_platform=target_sys_platform,
            binding_namespace_view=binding_namespace_view,
            namespace_own_writes=namespace_own_writes,
            source_body_producer=source_body_producer,
        )
        if cached_result is not None:
            cached_result["source_sha256"] = source_lease.source_sha256
            cached_results[module_name] = cached_result
            continue
        worker_payloads.append(
            (
                module_name,
                _module_worker_payload(
                    module_name,
                    module_path=module_path,
                    logical_source_path=logical_source_path,
                    source_lease=source_lease,
                    type_hint_policy=type_hint_policy,
                    module_execution_kind=module_execution_kind,
                    module_source_role=module_source_role,
                    namespace_premise=namespace_premise,
                    binding_namespace_view=binding_namespace_view,
                    namespace_own_writes=namespace_own_writes,
                    type_facts=type_facts,
                    enable_phi=enable_phi,
                    known_modules=known_modules_sorted,
                    direct_call_modules=direct_call_modules,
                    known_classes_snapshot=known_classes_snapshot,
                    stdlib_allowlist_sorted=stdlib_allowlist_sorted,
                    stdlib_allowlist_payload=stdlib_allowlist_payload,
                    module_functions=module_functions,
                    native_callable_exports=native_callable_exports,
                    native_python_exports=native_python_exports,
                    module_deps=module_deps,
                    module_chunking=module_chunking,
                    module_chunk_max_ops=module_chunk_max_ops,
                    module_dep_closures=module_dep_closures,
                    scoped_lowering_inputs=scoped_lowering_inputs,
                    scoped_inputs=scoped_inputs,
                    source_modules=module_graph,
                    scoped_known_classes_by_module=scoped_known_classes_by_module,
                    scoped_known_classes=scoped_known_classes,
                    target_python=target_python,
                    target_sys_platform=target_sys_platform,
                    frontend_phase_timeout=frontend_phase_timeout,
                ),
            )
        )
        if publication is not None:
            worker_payloads[-1][1]["source_body_publication"] = publication
    return cached_results, worker_payloads, context_digest_by_module


def _inject_async_exc(thread_id: int, exc_type: type | None) -> None:
    """Raise ``exc_type`` in the thread ``thread_id`` (or clear a pending one when
    ``exc_type`` is None) via the CPython async-exception API. This is what lets the
    phase timeout fire off the main thread and on platforms without SIGALRM."""
    import ctypes

    tid = ctypes.c_ulong(thread_id)
    exc = ctypes.py_object(exc_type) if exc_type is not None else ctypes.py_object()
    modified = ctypes.pythonapi.PyThreadState_SetAsyncExc(tid, exc)
    if modified > 1:
        # Should only ever touch one thread; undo to avoid corrupting others.
        ctypes.pythonapi.PyThreadState_SetAsyncExc(tid, ctypes.py_object())


@contextmanager
def _phase_timeout(timeout_s: float | None, *, phase_name: str):
    if timeout_s is None:
        yield
        return
    message = (
        f"{phase_name} timed out after {timeout_s:.1f}s (MOLT_FRONTEND_PHASE_TIMEOUT)"
    )

    # Precise path: on the POSIX main thread, SIGALRM/setitimer interrupts even
    # C-level calls. Everywhere else (Windows, or any worker thread — the parallel
    # lowering pool) fall through to a portable watchdog instead of silently
    # dropping the configured bound (configured != effective was the bug).
    if (
        os.name == "posix"
        and threading.current_thread() is threading.main_thread()
        and hasattr(signal, "setitimer")
        and hasattr(signal, "ITIMER_REAL")
    ):
        previous_handler = signal.getsignal(signal.SIGALRM)
        previous_timer = signal.getitimer(signal.ITIMER_REAL)

        def _timeout_handler(_signum: int, _frame: Any) -> None:
            raise TimeoutError(message)

        signal.signal(signal.SIGALRM, _timeout_handler)
        signal.setitimer(signal.ITIMER_REAL, timeout_s)
        try:
            yield
        finally:
            signal.setitimer(signal.ITIMER_REAL, 0.0, 0.0)
            signal.signal(signal.SIGALRM, previous_handler)
            if previous_timer[0] > 0 or previous_timer[1] > 0:
                signal.setitimer(
                    signal.ITIMER_REAL, previous_timer[0], previous_timer[1]
                )
        return

    # Portable watchdog: a daemon timer injects TimeoutError into THIS thread at the
    # next bytecode boundary (frontend lowering is Python-bytecode bound). Enforced
    # on Windows and inside worker threads, where SIGALRM is unavailable.
    thread_id = threading.get_ident()
    fired = threading.Event()

    def _fire() -> None:
        fired.set()
        _inject_async_exc(thread_id, TimeoutError)

    timer = threading.Timer(timeout_s, _fire)
    timer.daemon = True
    timer.start()
    try:
        yield
    finally:
        timer.cancel()
        if fired.is_set():
            # If the timer fired in the race window after work completed, a
            # TimeoutError may be pending-but-undelivered — clear it so it can't
            # strike unrelated later code. (No-op once it has been delivered.)
            _inject_async_exc(thread_id, None)

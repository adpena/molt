from __future__ import annotations

from dataclasses import dataclass

import contextlib
from collections import Counter
import functools
import time
from concurrent.futures import ProcessPoolExecutor
from concurrent.futures.process import BrokenProcessPool
from itertools import batched
from pathlib import Path
from typing import (
    TYPE_CHECKING,
    Any,
    Callable,
    Collection,
    Iterator,
    Mapping,
    Sequence,
    cast,
    MutableMapping,
)

from molt import compiler_process
from molt import input_report as _input_report
from molt.frontend import ClassId, ClassModel
from molt.type_facts import TypeFacts

from molt.cli.cache_fingerprints import _source_tree_fingerprint_transaction
from molt.cli import frontend_parallel as _frontend_parallel
from molt.cli import frontend_integration as _frontend_integration
from molt.cli import frontend_worker as _frontend_worker
from molt.cli.build_request import TypeHintPolicy
from molt.cli.models import (
    _FrontendIntegrationState,
    _FrontendLayerPlan,
    _FrontendModuleResultTimings,
    _FrontendParallelConfig,
    _FrontendParallelLayerState,
    _ModuleGraphMetadata,
    _PreparedFrontendRunTicket,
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
    _ModuleLoweringContext,
    _write_persisted_module_lowering,
)
from molt.cli.output import CliFailure as _CliFailure
from molt.target_python import (
    TargetPythonVersion,
)


if TYPE_CHECKING:
    from molt.cli.function_records import FunctionDigestSeed


_SubmitFrontendWork = Callable[[dict[str, Any]], Callable[[], dict[str, object]]]


@dataclass(frozen=True)
class _ParallelWorkerSubmission:
    module_name: str
    submitted_ns: int
    result: Callable[[], dict[str, object]]


@dataclass(frozen=True)
class _FrontendLayerRunResult:
    layer_state: _FrontendParallelLayerState
    layer_plan: _FrontendLayerPlan
    parallel_pool_usable: bool


@dataclass(frozen=True)
class _FrontendLayerExecutionContext:
    syntax_error_modules: Mapping[str, "ModuleSyntaxErrorInfo"]
    module_graph: Mapping[str, Path]
    module_source_catalog: _ModuleSourceCatalog
    project_root: Path | None
    type_hint_policy: "TypeHintPolicy"
    type_facts: TypeFacts | None
    enable_phi: bool
    known_modules: Collection[str]
    direct_call_modules: Collection[str]
    stdlib_allowlist: Collection[str]
    known_func_defaults: dict[str, dict[str, dict[str, Any]]]
    known_func_kinds: dict[str, dict[str, str]]
    native_callable_exports: Mapping[str, Mapping[str, Any]]
    native_python_exports: Collection[str]
    module_deps: dict[str, set[str]]
    source_modules: Collection[str]
    module_chunk_max_ops: int
    known_modules_sorted: tuple[str, ...]
    stdlib_allowlist_sorted: tuple[str, ...]
    module_dep_closures: dict[str, frozenset[str]]
    module_graph_metadata: "_ModuleGraphMetadata"
    module_chunking: bool
    scoped_lowering_inputs: "_ScopedLoweringInputs | None"
    frontend_module_costs: Mapping[str, float]
    stdlib_like_by_module: Mapping[str, bool]
    known_classes: Mapping[ClassId, ClassModel]
    target_python: TargetPythonVersion
    target_sys_platform: str | None
    frontend_phase_timeout: float | None
    scc_serial_modules: frozenset[str] = frozenset()


@dataclass(frozen=True)
class _FrontendLayerRuntimeHooks:
    warnings: list[str]
    frontend_parallel_details: MutableMapping[str, Any]
    record_frontend_parallel_worker_timing: Callable[..., dict[str, Any]]
    record_frontend_timing: Callable[..., None]
    integrate_module_frontend_result: Callable[..., str | None]
    fail: Callable[..., _CliFailure]
    json_output: bool
    run_serial_frontend_lower: Callable[
        [str, Path],
        tuple[
            dict[str, Any] | None,
            "_FrontendModuleResultTimings | None",
            _CliFailure | None,
        ],
    ]
    rust_owned_modules: frozenset[str] = frozenset()


@_source_tree_fingerprint_transaction()
def _prepare_frontend_execution(
    *,
    syntax_error_modules: dict[str, "ModuleSyntaxErrorInfo"],
    module_graph: Mapping[str, Path],
    module_source_catalog: _ModuleSourceCatalog,
    project_root: Path,
    type_hint_policy: TypeHintPolicy,
    type_facts: TypeFacts | None,
    enable_phi: bool,
    known_modules: Collection[str],
    direct_call_modules: Collection[str],
    stdlib_allowlist: Collection[str],
    known_func_defaults: dict[str, dict[str, dict[str, Any]]],
    known_func_kinds: dict[str, dict[str, str]],
    native_callable_exports: Mapping[str, Mapping[str, Any]],
    native_python_exports: Collection[str] = (),
    module_deps: dict[str, set[str]],
    module_chunk_max_ops: int,
    known_modules_sorted: tuple[str, ...],
    stdlib_allowlist_sorted: tuple[str, ...],
    module_dep_closures: dict[str, frozenset[str]],
    module_graph_metadata: _ModuleGraphMetadata,
    module_chunking: bool,
    scoped_lowering_inputs: _ScopedLoweringInputs,
    frontend_module_costs: Mapping[str, float],
    stdlib_like_by_module: Mapping[str, bool],
    known_classes: dict[ClassId, ClassModel],
    frontend_phase_timeout: float | None,
    record_frontend_timing: Callable[..., None],
    fail: Callable[..., int],
    json_output: bool,
    warnings: list[str],
    frontend_parallel_details: dict[str, Any],
    record_frontend_parallel_worker_timing: Callable[..., dict[str, Any]],
    target_python: TargetPythonVersion,
    target_sys_platform: str | None,
    scc_serial_modules: frozenset[str] = frozenset(),
) -> tuple[
    _FrontendLayerExecutionContext,
    _FrontendLayerRuntimeHooks,
    _FrontendIntegrationState,
]:
    source_modules = tuple(module_graph)
    frontend_layer_execution_context = _FrontendLayerExecutionContext(
        syntax_error_modules=syntax_error_modules,
        module_graph=module_graph,
        module_source_catalog=module_source_catalog,
        project_root=project_root,
        type_hint_policy=type_hint_policy,
        type_facts=type_facts,
        enable_phi=enable_phi,
        known_modules=known_modules,
        direct_call_modules=direct_call_modules,
        stdlib_allowlist=stdlib_allowlist,
        known_func_defaults=known_func_defaults,
        known_func_kinds=known_func_kinds,
        native_callable_exports=native_callable_exports,
        native_python_exports=native_python_exports,
        module_deps=module_deps,
        source_modules=source_modules,
        module_chunk_max_ops=module_chunk_max_ops,
        known_modules_sorted=known_modules_sorted,
        stdlib_allowlist_sorted=stdlib_allowlist_sorted,
        module_dep_closures=module_dep_closures,
        module_graph_metadata=module_graph_metadata,
        module_chunking=module_chunking,
        scoped_lowering_inputs=scoped_lowering_inputs,
        frontend_module_costs=frontend_module_costs,
        stdlib_like_by_module=stdlib_like_by_module,
        known_classes=known_classes,
        target_python=target_python,
        target_sys_platform=target_sys_platform,
        frontend_phase_timeout=frontend_phase_timeout,
        scc_serial_modules=scc_serial_modules,
    )
    serial_frontend_lowering_context = _SerialFrontendLoweringContext(
        syntax_error_modules=syntax_error_modules,
        module_source_catalog=module_source_catalog,
        project_root=project_root,
        type_hint_policy=type_hint_policy,
        type_facts=type_facts,
        enable_phi=enable_phi,
        known_modules=known_modules,
        direct_call_modules=direct_call_modules,
        stdlib_allowlist=stdlib_allowlist,
        known_func_defaults=known_func_defaults,
        known_func_kinds=known_func_kinds,
        native_callable_exports=native_callable_exports,
        native_python_exports=native_python_exports,
        module_deps=module_deps,
        source_modules=source_modules,
        module_chunking=module_chunking,
        module_chunk_max_ops=module_chunk_max_ops,
        known_modules_sorted=known_modules_sorted,
        stdlib_allowlist_sorted=stdlib_allowlist_sorted,
        module_dep_closures=module_dep_closures,
        scoped_lowering_inputs=scoped_lowering_inputs,
        module_graph_metadata=module_graph_metadata,
        known_classes=known_classes,
        frontend_phase_timeout=frontend_phase_timeout,
        target_python=target_python,
        target_sys_platform=target_sys_platform,
    )
    serial_frontend_lowering_hooks = _SerialFrontendLoweringHooks(
        record_frontend_timing=record_frontend_timing,
        fail=fail,
        json_output=json_output,
    )
    integration_state = _FrontendIntegrationState(
        functions=[],
        known_classes=known_classes,
    )

    def _run_serial_frontend_lower(
        module_name: str,
        module_path: Path,
    ) -> tuple[
        dict[str, Any] | None,
        _FrontendModuleResultTimings | None,
        _CliFailure | None,
    ]:
        return _frontend_worker._run_serial_frontend_lower_with_context(
            module_name,
            module_path,
            lowering_context=serial_frontend_lowering_context,
            lowering_hooks=serial_frontend_lowering_hooks,
        )

    source_lowering_totals: Counter[str] = Counter(cached_modules=0, cached_bodies=0)
    frontend_parallel_details["source_lowering"] = source_lowering_totals
    frontend_layer_runtime_hooks = _FrontendLayerRuntimeHooks(
        warnings=warnings,
        frontend_parallel_details=frontend_parallel_details,
        record_frontend_parallel_worker_timing=record_frontend_parallel_worker_timing,
        record_frontend_timing=record_frontend_timing,
        integrate_module_frontend_result=functools.partial(
            _frontend_integration._integrate_module_frontend_result_with_state,
            integration_state,
            source_lowering_totals=source_lowering_totals,
        ),
        fail=fail,
        json_output=json_output,
        run_serial_frontend_lower=_run_serial_frontend_lower,
    )
    return (
        frontend_layer_execution_context,
        frontend_layer_runtime_hooks,
        integration_state,
    )


def _run_frontend_parallel_enabled_layers(
    module_layers: Sequence[Sequence[str]],
    *,
    execution_context: _FrontendLayerExecutionContext,
    runtime_hooks: _FrontendLayerRuntimeHooks,
    frontend_parallel_config: _FrontendParallelConfig,
    frontend_parallel_layers: list[dict[str, Any]],
) -> _CliFailure | None:
    parallel_pool_usable = True
    executor: ProcessPoolExecutor | None = None

    def submit(payload: dict[str, Any]) -> Callable[[], dict[str, object]]:
        nonlocal executor
        if executor is None:
            executor = ProcessPoolExecutor(
                max_workers=frontend_parallel_config.workers,
                mp_context=compiler_process.worker_context(),
                initializer=compiler_process.worker_initializer,
                initargs=(_input_report.worker_log_dir(),),
            )
        return executor.submit(
            _frontend_worker._frontend_lower_module_worker, payload
        ).result

    try:
        for layer_index, layer in enumerate(module_layers):
            layer_started_ns = time.time_ns()
            # The next layer only replaces a broken pool if it needs workers.
            if not parallel_pool_usable:
                assert executor is not None
                executor.shutdown(wait=False, cancel_futures=True)
                executor = None
                parallel_pool_usable = True
            layer_run_result, layer_error = _run_frontend_layer(
                layer,
                layer_index=layer_index,
                submit=submit,
                execution_context=execution_context,
                runtime_hooks=runtime_hooks,
                frontend_parallel_config=frontend_parallel_config,
                parallel_pool_usable=parallel_pool_usable,
            )
            if layer_error is not None:
                return layer_error
            assert layer_run_result is not None
            layer_state = layer_run_result.layer_state
            layer_plan = layer_run_result.layer_plan
            parallel_pool_usable = layer_run_result.parallel_pool_usable
            _frontend_parallel._append_frontend_parallel_layer_detail(
                frontend_parallel_layers,
                layer_index=layer_index,
                layer_mode=layer_plan.mode,
                layer_policy_reason=layer_plan.policy_reason,
                module_names=layer,
                candidate_count=len(layer_plan.candidates),
                workers=layer_plan.workers,
                timing_items=layer_state.recorded_worker_timings,
                predicted_cost_total=layer_plan.predicted_cost_total,
                effective_min_predicted_cost=layer_plan.effective_min_predicted_cost,
                stdlib_candidates=layer_plan.stdlib_candidates,
                target_cost_per_worker=frontend_parallel_config.target_cost_per_worker,
                started_ns=layer_started_ns,
                finished_ns=time.time_ns(),
                fallback_reason=layer_state.fallback_reason,
            )
    finally:
        if executor is not None:
            executor.shutdown(wait=True)
    return None


@_source_tree_fingerprint_transaction()
def _run_frontend_pipeline(
    *,
    prepared_frontend_run_ticket: _PreparedFrontendRunTicket,
) -> _CliFailure | None:
    frontend_parallel_config = prepared_frontend_run_ticket.frontend_parallel_config
    frontend_parallel_layers = prepared_frontend_run_ticket.frontend_parallel_layers
    frontend_layer_execution_context = (
        prepared_frontend_run_ticket.frontend_layer_execution_context
    )
    frontend_layer_runtime_hooks = (
        prepared_frontend_run_ticket.frontend_layer_runtime_hooks
    )
    if frontend_parallel_config.enabled:
        frontend_layer_error = _run_frontend_parallel_enabled_layers(
            prepared_frontend_run_ticket.module_layers,
            execution_context=frontend_layer_execution_context,
            runtime_hooks=frontend_layer_runtime_hooks,
            frontend_parallel_config=frontend_parallel_config,
            frontend_parallel_layers=frontend_parallel_layers,
        )
    else:
        frontend_layer_error = _run_frontend_serial_disabled_layers(
            prepared_frontend_run_ticket.module_order,
            execution_context=frontend_layer_execution_context,
            runtime_hooks=frontend_layer_runtime_hooks,
            frontend_parallel_layers=frontend_parallel_layers,
            frontend_parallel_config=frontend_parallel_config,
        )
    if frontend_layer_error is not None:
        return frontend_layer_error
    _frontend_parallel._summarize_frontend_parallel_worker_timings(
        prepared_frontend_run_ticket.frontend_parallel_details,
        prepared_frontend_run_ticket.frontend_parallel_worker_timings,
    )
    return None


def _run_frontend_serial_disabled_layers(
    module_order: Sequence[str],
    *,
    execution_context: _FrontendLayerExecutionContext,
    runtime_hooks: _FrontendLayerRuntimeHooks,
    frontend_parallel_layers: list[dict[str, Any]],
    frontend_parallel_config: _FrontendParallelConfig,
) -> _CliFailure | None:
    serial_layer_started_ns = time.time_ns()
    serial_layer_state = _frontend_parallel._fresh_frontend_parallel_layer_state()
    serial_error = _run_frontend_serial_layer_modules(
        module_order,
        module_graph=execution_context.module_graph,
        module_source_catalog=execution_context.module_source_catalog,
        run_serial_frontend_lower=runtime_hooks.run_serial_frontend_lower,
        record_frontend_parallel_worker_timing=runtime_hooks.record_frontend_parallel_worker_timing,
        integrate_module_frontend_result=runtime_hooks.integrate_module_frontend_result,
        fail=runtime_hooks.fail,
        json_output=runtime_hooks.json_output,
        layer_state=serial_layer_state,
        layer_index=0,
        serial_mode="serial_disabled",
    )
    if serial_error is not None:
        return serial_error
    _frontend_parallel._append_frontend_serial_disabled_layer_detail(
        frontend_parallel_layers,
        module_order=module_order,
        serial_layer_state=serial_layer_state,
        frontend_module_costs=execution_context.frontend_module_costs,
        stdlib_like_by_module=execution_context.stdlib_like_by_module,
        frontend_parallel_config=frontend_parallel_config,
        serial_layer_started_ns=serial_layer_started_ns,
    )
    return None


def _run_frontend_parallel_layer_batches(
    candidates: Sequence[str],
    *,
    layer_workers: int,
    submit: _SubmitFrontendWork,
    known_classes_snapshot_source: Mapping[ClassId, ClassModel],
    module_graph: Mapping[str, Path],
    module_source_catalog: _ModuleSourceCatalog,
    project_root: Path | None,
    type_hint_policy: TypeHintPolicy,
    type_facts: TypeFacts | None,
    enable_phi: bool,
    known_modules: Collection[str],
    direct_call_modules: Collection[str],
    stdlib_allowlist: Collection[str],
    known_func_defaults: dict[str, dict[str, dict[str, Any]]],
    known_func_kinds: dict[str, dict[str, str]],
    native_callable_exports: Mapping[str, Mapping[str, Any]],
    native_python_exports: Collection[str] = (),
    module_deps: dict[str, set[str]],
    module_chunk_max_ops: int,
    known_modules_sorted: tuple[str, ...],
    stdlib_allowlist_sorted: tuple[str, ...],
    module_dep_closures: dict[str, frozenset[str]],
    module_graph_metadata: _ModuleGraphMetadata,
    module_chunking: bool,
    scoped_lowering_inputs: _ScopedLoweringInputs | None,
    target_python: TargetPythonVersion,
    target_sys_platform: str | None,
    frontend_phase_timeout: float | None = None,
) -> tuple[_FrontendParallelLayerState, str | None, str | None, bool]:
    layer_state = _frontend_parallel._fresh_frontend_parallel_layer_state()
    known_classes_snapshot = _frontend_parallel._known_classes_snapshot_copy(
        known_classes_snapshot_source
    )
    scoped_known_classes_by_module = _build_scoped_known_classes_snapshot(
        candidates,
        module_deps=module_deps,
        module_dep_closures=module_dep_closures,
        known_classes_snapshot=known_classes_snapshot,
    )

    def admit_misses() -> Iterator[tuple[str, dict[str, Any]]]:
        # Probe before scheduling. Cache hits must not occupy the slots that
        # could otherwise bring independent misses together in one worker wave.
        for batch in batched(candidates, layer_workers):
            (
                cached_results,
                worker_payloads,
                context_digest_by_module,
            ) = _frontend_worker._prepare_frontend_parallel_batch(
                batch,
                module_graph=module_graph,
                module_source_catalog=module_source_catalog,
                project_root=project_root,
                known_classes_snapshot=known_classes_snapshot,
                type_hint_policy=type_hint_policy,
                type_facts=type_facts,
                enable_phi=enable_phi,
                known_modules=known_modules,
                direct_call_modules=direct_call_modules,
                stdlib_allowlist=stdlib_allowlist,
                known_func_defaults=known_func_defaults,
                known_func_kinds=known_func_kinds,
                native_callable_exports=native_callable_exports,
                native_python_exports=native_python_exports,
                module_deps=module_deps,
                module_chunk_max_ops=module_chunk_max_ops,
                known_modules_sorted=known_modules_sorted,
                stdlib_allowlist_sorted=stdlib_allowlist_sorted,
                module_dep_closures=module_dep_closures,
                module_graph_metadata=module_graph_metadata,
                module_chunking=module_chunking,
                scoped_lowering_inputs=scoped_lowering_inputs,
                scoped_known_classes_by_module=scoped_known_classes_by_module,
                target_python=target_python,
                target_sys_platform=target_sys_platform,
                frontend_phase_timeout=frontend_phase_timeout,
            )
            layer_state.context_digests.update(context_digest_by_module)
            for module_name, cached_result in cached_results.items():
                _frontend_parallel._record_parallel_cached_module_result(
                    layer_state,
                    module_name,
                    cached_result,
                )
            yield from worker_payloads

    batches = batched(admit_misses(), layer_workers)
    while True:
        try:
            batch = next(batches, ())
        except PythonSourceChangedError as exc:
            return layer_state, str(exc), None, False
        if not batch:
            break
        use_workers = len(batch) > 1
        submissions: list[_ParallelWorkerSubmission] = []
        for module_name, payload in batch:
            submitted_ns = time.time_ns()
            get_result = (
                submit(payload)
                if use_workers
                else functools.partial(
                    _frontend_worker._frontend_lower_module_worker, payload
                )
            )
            submissions.append(
                _ParallelWorkerSubmission(module_name, submitted_ns, get_result)
            )
        for submission in submissions:
            module_name = submission.module_name
            try:
                result = submission.result()
                received_ns = time.time_ns()
                # Persist THE MOMENT this module's lowering succeeds, not at the
                # end of the layer (observed_inputs.md invariant 4: a killed /
                # failed build must not forfeit completed steps). The parent used
                # to defer every parallel persist to the post-layer consume loop,
                # so a mid-layer kill (memory_guard SIGTERM / OOM / timeout) or a
                # later sibling module's failure discarded EVERY already-lowered
                # module in the in-flight layer -> full re-lower on retry. Writing
                # here mirrors the serial worker (which already persists in-proc)
                # so a retry pays only failed-step-forward. Content-addressed and
                # idempotent; the shared tier survives a target/ wipe.
                if result.get("ok") and not result.get("source_body_error", False):
                    result["function_digest_seeds"] = (
                        _write_parallel_persisted_module_lowering(
                            project_root=project_root,
                            module_name=module_name,
                            module_path=module_graph[module_name],
                            source_lease=module_source_catalog.lease_for(
                                module_name, module_graph[module_name]
                            ),
                            worker_mode="parallel" if use_workers else "serial",
                            context_digest=layer_state.context_digests.get(module_name),
                            result=result,
                        )
                    )
                    context = layer_state.context_digests.get(module_name)
                    if context is not None:
                        result["lowering_context"] = context
                _frontend_parallel._record_parallel_worker_result(
                    layer_state,
                    module_name=module_name,
                    result=result,
                    submitted_ns=submission.submitted_ns,
                    received_ns=received_ns,
                    in_worker=use_workers,
                )
            except PythonSourceChangedError as exc:
                return layer_state, str(exc), None, False
            except BrokenProcessPool as exc:
                # The pool itself died (a worker process crashed): no future in
                # or after this batch can complete. Report it as pool-broken so
                # the caller recreates the executor once rather than latching
                # parallelism off for the rest of the build. Modules absent from
                # layer_state.results are re-lowered serially by the caller.
                return (
                    layer_state,
                    None,
                    f"{module_graph[module_name]}: {exc}",
                    True,
                )
            except Exception as exc:
                # A single module raised inside an otherwise-healthy pool. Leave
                # the successful results in place; the caller re-lowers only the
                # modules missing from layer_state.results and keeps the pool for
                # subsequent layers.
                return (
                    layer_state,
                    None,
                    f"{module_graph[module_name]}: {exc}",
                    False,
                )
    return layer_state, None, None, False


def _validate_frontend_module_source(
    source_lease: _ModuleSourceLease, module_path: Path, result: Mapping[str, Any]
) -> None:
    try:
        source_lease.validate_path(module_path)
    except ValueError as exc:
        raise PythonSourceChangedError(str(exc)) from exc
    if result.get("source_sha256") != source_lease.source_sha256:
        raise PythonSourceChangedError(
            f"Frontend result source generation does not match its lease: {source_lease.path}"
        )


def _write_parallel_persisted_module_lowering(
    *,
    project_root: Path | None,
    module_name: str,
    module_path: Path,
    source_lease: _ModuleSourceLease,
    worker_mode: str,
    context_digest: _ModuleLoweringContext | None,
    result: Mapping[str, Any],
) -> tuple[FunctionDigestSeed, ...]:
    _validate_frontend_module_source(source_lease, module_path, result)
    if (
        project_root is None
        or worker_mode == "parallel_cache_hit"
        or context_digest is None
    ):
        return tuple(result.get("function_digest_seeds", ()))
    with contextlib.suppress(OSError):
        return _write_persisted_module_lowering(
            module_path,
            module_name=module_name,
            source_lease=source_lease,
            context_digest=context_digest,
            result={key: value for key, value in result.items() if key != "ok"},
        )

    return ()


def _consume_frontend_module_result(
    module_name: str,
    module_path: Path,
    result: Mapping[str, Any],
    *,
    source_lease: _ModuleSourceLease,
    result_timings: _FrontendModuleResultTimings | None = None,
    record_frontend_timing: Callable[..., None] | None,
    integrate_module_frontend_result: Callable[..., str | None],
    fail: Callable[..., _CliFailure],
    json_output: bool,
) -> _CliFailure | None:
    try:
        _validate_frontend_module_source(source_lease, module_path, result)
    except PythonSourceChangedError as exc:
        return fail(str(exc), json_output, command="build")
    timings = result_timings or _frontend_parallel._frontend_result_timings(result)
    if record_frontend_timing is not None:
        record_frontend_timing(
            module_name=module_name,
            module_path=module_path,
            visit_s=timings.visit_s,
            lower_s=timings.lower_s,
            total_s=timings.total_s,
        )
    counts = Counter(
        {"cached_modules": 1, "cached_bodies": len(result["functions"])}
        if timings.cache_hit
        else result.get("source_lowering_counts", {})
    )
    if not counts["rust_module_initializers"]:
        counts["python_module_initializers"] += 1
        if not timings.cache_hit:
            counts["python_modules_visited"] += 1
    integration_error = integrate_module_frontend_result(
        module_name,
        ir_functions=cast(list[dict[str, Any]], result["functions"]),
        source_lowering_counts=counts,
        function_metadata=result.get("function_metadata"),
        function_digest_seeds=result.get("function_digest_seeds", ()),
        lowering_inputs=result.get("lowering_context"),
        func_code_ids=cast(dict[str, int], result["func_code_ids"]),
        local_classes=_known_classes_from_payload(result["local_classes"]),
    )
    if integration_error is not None:
        return fail(integration_error, json_output, command="build")
    return None


def _consume_frontend_parallel_layer_result(
    *,
    layer_state: _FrontendParallelLayerState,
    record_frontend_parallel_worker_timing: Callable[..., dict[str, Any]],
    record_frontend_timing: Callable[..., None],
    integrate_module_frontend_result: Callable[..., str | None],
    fail: Callable[..., _CliFailure],
    json_output: bool,
    project_root: Path | None,
    layer_index: int,
    module_name: str,
    module_path: Path,
    source_lease: _ModuleSourceLease,
    result: Mapping[str, Any],
    target_python: TargetPythonVersion,
) -> _CliFailure | None:
    result_error = _frontend_parallel._frontend_parallel_result_error(
        module_name, result
    )
    if result_error is not None:
        return fail(result_error, json_output, command="build")
    result_timings = _frontend_parallel._frontend_result_timings(result)
    # Persistence now happens eagerly in _run_frontend_parallel_layer_batches the
    # moment each worker's future resolves (observed_inputs.md invariant 4), so the
    # consume loop only records timing and integrates -- it no longer defers the
    # per-module cache write to end-of-layer. cache-hit results were persisted
    # when first produced, and serial-fallback results persist in-worker
    # (_lower_module_serial_with_context), so no result path loses its write.
    _frontend_parallel._record_parallel_layer_module_timing(
        layer_state=layer_state,
        record_frontend_parallel_worker_timing=record_frontend_parallel_worker_timing,
        layer_index=layer_index,
        module_name=module_name,
        module_path=module_path,
        result_timings=result_timings,
        worker_timing=layer_state.worker_timings_by_module.get(module_name),
    )
    return _consume_frontend_module_result(
        module_name=module_name,
        module_path=module_path,
        result=result,
        source_lease=source_lease,
        result_timings=result_timings,
        record_frontend_timing=record_frontend_timing,
        integrate_module_frontend_result=integrate_module_frontend_result,
        fail=fail,
        json_output=json_output,
    )


def _consume_frontend_serial_layer_result(
    *,
    record_frontend_parallel_worker_timing: Callable[..., dict[str, Any]],
    integrate_module_frontend_result: Callable[..., str | None],
    fail: Callable[..., _CliFailure],
    json_output: bool,
    layer_state: _FrontendParallelLayerState,
    layer_index: int,
    module_name: str,
    module_path: Path,
    source_lease: _ModuleSourceLease,
    result: Mapping[str, Any],
    result_timings: _FrontendModuleResultTimings,
    serial_mode: str,
) -> _CliFailure | None:
    if result.get("source_lowering_counts", {}).get("rust_module_initializers"):
        timing_mode = "rust_module_initializer"
    else:
        timing_mode = "serial_cache_hit" if result_timings.cache_hit else serial_mode
    _frontend_parallel._record_serial_frontend_worker_timing(
        record_frontend_parallel_worker_timing=record_frontend_parallel_worker_timing,
        recorded_worker_timings=layer_state.recorded_worker_timings,
        layer_index=layer_index,
        module_name=module_name,
        module_path=module_path,
        mode=timing_mode,
        total_s=result_timings.total_s,
        reused_s=result_timings.reused_s,
    )
    return _consume_frontend_module_result(
        module_name=module_name,
        module_path=module_path,
        result=result,
        source_lease=source_lease,
        result_timings=result_timings,
        record_frontend_timing=None,
        integrate_module_frontend_result=integrate_module_frontend_result,
        fail=fail,
        json_output=json_output,
    )


def _run_frontend_serial_layer_modules(
    module_names: Sequence[str],
    *,
    module_graph: Mapping[str, Path],
    module_source_catalog: _ModuleSourceCatalog,
    run_serial_frontend_lower: Callable[
        [str, Path],
        tuple[
            dict[str, Any] | None,
            _FrontendModuleResultTimings | None,
            _CliFailure | None,
        ],
    ],
    record_frontend_parallel_worker_timing: Callable[..., dict[str, Any]],
    integrate_module_frontend_result: Callable[..., str | None],
    fail: Callable[..., _CliFailure],
    json_output: bool,
    layer_state: _FrontendParallelLayerState,
    layer_index: int,
    serial_mode: str,
) -> _CliFailure | None:
    for module_name in module_names:
        module_path = module_graph[module_name]
        result, result_timings, lower_error = run_serial_frontend_lower(
            module_name,
            module_path,
        )
        if lower_error is not None:
            return lower_error
        assert result is not None
        assert result_timings is not None
        consume_error = _consume_frontend_serial_layer_result(
            record_frontend_parallel_worker_timing=record_frontend_parallel_worker_timing,
            integrate_module_frontend_result=integrate_module_frontend_result,
            fail=fail,
            json_output=json_output,
            layer_state=layer_state,
            layer_index=layer_index,
            module_name=module_name,
            module_path=module_path,
            source_lease=module_source_catalog.lease_for(module_name, module_path),
            result=result,
            result_timings=result_timings,
            serial_mode=serial_mode,
        )
        if consume_error is not None:
            return consume_error
    return None


@_source_tree_fingerprint_transaction()
def _run_frontend_layer(
    layer: Sequence[str],
    *,
    layer_index: int,
    submit: _SubmitFrontendWork,
    execution_context: _FrontendLayerExecutionContext,
    runtime_hooks: _FrontendLayerRuntimeHooks,
    frontend_parallel_config: _FrontendParallelConfig,
    parallel_pool_usable: bool,
) -> tuple[_FrontendLayerRunResult | None, _CliFailure | None]:
    layer_state = _frontend_parallel._fresh_frontend_parallel_layer_state()
    layer_plan = _frontend_parallel._frontend_layer_plan(
        tuple(
            module for module in layer if module not in runtime_hooks.rust_owned_modules
        ),
        syntax_error_modules=execution_context.syntax_error_modules,
        module_source_catalog=execution_context.module_source_catalog,
        module_graph=execution_context.module_graph,
        module_deps=execution_context.module_deps,
        frontend_module_costs=execution_context.frontend_module_costs,
        stdlib_like_by_module=execution_context.stdlib_like_by_module,
        frontend_parallel_config=frontend_parallel_config,
        parallel_pool_usable=parallel_pool_usable,
        scc_serial_modules=execution_context.scc_serial_modules,
    )
    if layer_plan.mode == "parallel":
        layer_state, batch_error, layer_failure_detail, pool_broken = (
            _run_frontend_parallel_layer_batches(
                layer_plan.candidates,
                layer_workers=layer_plan.workers,
                submit=submit,
                known_classes_snapshot_source=execution_context.known_classes,
                module_graph=execution_context.module_graph,
                module_source_catalog=execution_context.module_source_catalog,
                project_root=execution_context.project_root,
                type_hint_policy=execution_context.type_hint_policy,
                type_facts=execution_context.type_facts,
                enable_phi=execution_context.enable_phi,
                known_modules=execution_context.known_modules,
                direct_call_modules=execution_context.direct_call_modules,
                stdlib_allowlist=execution_context.stdlib_allowlist,
                known_func_defaults=execution_context.known_func_defaults,
                known_func_kinds=execution_context.known_func_kinds,
                native_callable_exports=execution_context.native_callable_exports,
                native_python_exports=execution_context.native_python_exports,
                module_deps=execution_context.module_deps,
                module_chunk_max_ops=execution_context.module_chunk_max_ops,
                known_modules_sorted=execution_context.known_modules_sorted,
                stdlib_allowlist_sorted=execution_context.stdlib_allowlist_sorted,
                module_dep_closures=execution_context.module_dep_closures,
                module_graph_metadata=execution_context.module_graph_metadata,
                module_chunking=execution_context.module_chunking,
                scoped_lowering_inputs=execution_context.scoped_lowering_inputs,
                target_python=execution_context.target_python,
                target_sys_platform=execution_context.target_sys_platform,
                frontend_phase_timeout=execution_context.frontend_phase_timeout,
            )
        )
        if batch_error is not None:
            return None, runtime_hooks.fail(
                batch_error, runtime_hooks.json_output, command="build"
            )
        if layer_failure_detail is not None:
            # Isolate the failure to the module(s) that did not complete. We keep
            # every already-lowered result in layer_state and let the shared
            # re-lowering loop below re-run only the modules missing from it,
            # serially. We only surrender the pool when it is genuinely broken
            # (a worker process crashed); a transient per-module exception must
            # not disable parallelism for the rest of the build.
            _frontend_parallel._note_frontend_parallel_layer_failure(
                frontend_parallel_details=runtime_hooks.frontend_parallel_details,
                warnings=runtime_hooks.warnings,
                failure_detail=layer_failure_detail,
                pool_broken=pool_broken,
            )
            layer_state.fallback_reason = layer_failure_detail
            layer_plan = _FrontendLayerPlan(
                candidates=layer_plan.candidates,
                predicted_cost_total=layer_plan.predicted_cost_total,
                effective_min_predicted_cost=layer_plan.effective_min_predicted_cost,
                stdlib_candidates=layer_plan.stdlib_candidates,
                workers=layer_plan.workers,
                policy_reason=(
                    "worker_pool_broken_recreate"
                    if pool_broken
                    else "worker_error_isolated_serial"
                ),
                mode=layer_plan.mode,
            )
            if pool_broken:
                parallel_pool_usable = False

    for module_name in layer:
        module_path = execution_context.module_graph[module_name]
        result = _frontend_parallel._take_frontend_parallel_layer_result(
            layer_state, module_name
        )
        if result is not None:
            consume_error = _consume_frontend_parallel_layer_result(
                layer_state=layer_state,
                record_frontend_parallel_worker_timing=runtime_hooks.record_frontend_parallel_worker_timing,
                record_frontend_timing=runtime_hooks.record_frontend_timing,
                integrate_module_frontend_result=runtime_hooks.integrate_module_frontend_result,
                fail=runtime_hooks.fail,
                json_output=runtime_hooks.json_output,
                project_root=execution_context.project_root,
                layer_index=layer_index,
                module_name=module_name,
                module_path=module_path,
                source_lease=execution_context.module_source_catalog.lease_for(
                    module_name, module_path
                ),
                result=result,
                target_python=execution_context.target_python,
            )
            if consume_error is not None:
                return None, consume_error
            continue
        serial_error = _run_frontend_serial_layer_modules(
            [module_name],
            module_graph=execution_context.module_graph,
            module_source_catalog=execution_context.module_source_catalog,
            run_serial_frontend_lower=runtime_hooks.run_serial_frontend_lower,
            record_frontend_parallel_worker_timing=runtime_hooks.record_frontend_parallel_worker_timing,
            integrate_module_frontend_result=runtime_hooks.integrate_module_frontend_result,
            fail=runtime_hooks.fail,
            json_output=runtime_hooks.json_output,
            layer_state=layer_state,
            layer_index=layer_index,
            serial_mode=_frontend_parallel._frontend_serial_worker_mode(
                layer_plan.mode
            ),
        )
        if serial_error is not None:
            return None, serial_error
    return (
        _FrontendLayerRunResult(
            layer_state=layer_state,
            layer_plan=layer_plan,
            parallel_pool_usable=parallel_pool_usable,
        ),
        None,
    )

from __future__ import annotations

from molt.compilation_target import Target, TargetKind, is_wasm_target

from molt.cli.native_symbol_inspection import (
    NativeSymbolInspectionError,
)

import contextlib
import time
from dataclasses import replace
from pathlib import Path
from typing import Generator

from molt import file_publication
from molt.artifact_publication import discard_staged_output

from molt.cli import backend_compile as _backend_compile
from molt.cli import backend_ir as _backend_ir
from molt.cli import backend_ir_analysis_cache as _backend_ir_analysis_cache
from molt.cli.app_export_contract import build_app_export_contract
from molt.cli.atomic_io import _atomic_write_json
from molt.cli.artifact_sync import _artifact_sync_state_path
from molt.cli import backend_output_pipeline as _backend_output_pipeline
from molt.cli import factgraph as _factgraph
from molt.cli.build_request import FactGraphRequest
from molt.cli import frontend_pipeline as _frontend_pipeline
from molt.cli import runtime_features as _runtime_features
from molt.cli.backend_artifact_contract import resolve_backend_artifact_contract
from molt.cli.backend_cache import _stdlib_modules
from molt.cli.function_references import FunctionReferenceIndex
from molt.cli.syntax_facts import _PinnedLinkHost
from molt.cli.link_preparation import HeldBackendProgram, prepare_backend_link
from molt.cli.required_features import required_link_features as project_link_features
from molt.cli.syntax_facts import SyntaxFactsError
from molt.cli.backend_execution import _write_backend_ir_lease
from molt.cli.backend_ir_transport import BackendIrLease, BackendIrProgram
from molt.cli.command_runtime import _run_subprocess_captured_to_tempfiles
from molt.cli.build_diagnostics import _emit_build_diagnostics_for_result
from molt.cli.config_resolution import DEFAULT_STDLIB_PROFILE, ENTRY_OVERRIDE_ENV
from molt.cli.external_native import _external_native_artifact_output_custody_error
from molt.cli.build_request import BuildProfile
from molt.cli.models import (
    _PreparedBuildConfig,
    _PreparedBuildPreamble,
    _PreparedBuildRoots,
    _ResolvedBuildEntry,
)
from molt.cli.build_output_layout import _BuildOutputLayout
from molt.cli.output import (
    emit_json as _emit_json,
    fail as _fail,
    json_payload as _json_payload,
    subprocess_output_text as _subprocess_output_text,
)


@contextlib.contextmanager
def _staged_backend_output(
    output_layout: _BuildOutputLayout,
    *,
    project_root: Path,
    wasm_application_archive: bool = False,
) -> Generator[tuple[_BuildOutputLayout, Path | None]]:
    """Keep requested backend artifacts private through source admission."""
    if not (output_layout.emit_mode == "obj" or output_layout.is_wasm):
        yield output_layout, None
        return
    destination = file_publication.canonical_file_leaf(
        output_layout.output_artifact, create_parent=True, role="backend output"
    )
    candidate = file_publication.staged_file_path(
        destination,
        purpose="backend-output",
        suffix=".a" if wasm_application_archive else (destination.suffix or ".o"),
    )
    sync_state = _artifact_sync_state_path(project_root, candidate)
    try:
        yield replace(output_layout, output_artifact=candidate), destination
    finally:
        discard_staged_output(candidate)
        # This receipt belongs to the unique private stage, never to the public
        # object or immutable backend cache. It cannot be reused after exit.
        discard_staged_output(sync_state)


def _run_backend_pipeline(
    *,
    prepared_build_preamble: _PreparedBuildPreamble,
    prepared_build_roots: _PreparedBuildRoots,
    prepared_build_config: _PreparedBuildConfig,
    resolved_build_entry: _ResolvedBuildEntry,
    prepared_frontend_pipeline_bundle: _frontend_pipeline._PreparedFrontendPipelineBundle,
    prepared_backend_ir: _backend_ir._PreparedBackendIR,
    profile: BuildProfile,
    json_output: bool,
    target: Target,
    cache_dir: str | None,
    cache: bool,
    cache_report: bool,
    deterministic: bool,
    trusted: bool,
    verbose: bool,
    require_linked: bool,
    capture_link_inputs: bool = False,
    wasm_opt_level: str | None = "Oz",
    precompile: bool = False,
    snapshot: bool = False,
    stdlib_profile: str | None = DEFAULT_STDLIB_PROFILE,
    bolt_requested: bool = False,
    bolt_training_cmd: str | None = None,
    fact_graph_request: FactGraphRequest | None = None,
    link_scope: contextlib.ExitStack | None = None,
    link_host: _PinnedLinkHost | None = None,
) -> int:

    def return_after_build_diagnostics(result: int) -> int:
        return _emit_build_diagnostics_for_result(
            result,
            diagnostics_enabled=prepared_build_preamble.diagnostics_enabled,
            build_diagnostics_payload=build_diagnostics_payload,
            json_output=json_output,
            verbosity=prepared_build_preamble.resolved_diagnostics_verbosity,
        )

    if prepared_build_preamble.diagnostics_enabled:
        prepared_build_preamble.phase_starts["backend_prepare"] = time.perf_counter()
    prepared_frontend_run_ticket = (
        prepared_frontend_pipeline_bundle.prepared_frontend_run_ticket
    )
    module_graph = prepared_frontend_pipeline_bundle.module_graph
    output_layout = prepared_frontend_pipeline_bundle.output_layout
    build_diagnostics_payload = (
        prepared_frontend_pipeline_bundle.build_diagnostics_payload
    )
    record_binary_image_analysis = (
        prepared_frontend_pipeline_bundle.record_binary_image_analysis
    )
    artifacts_root = prepared_frontend_pipeline_bundle.artifacts_root
    native_artifact_plan = prepared_frontend_pipeline_bundle.native_artifact_plan
    native_artifact_custody_error = _external_native_artifact_output_custody_error(
        native_artifact_plan=native_artifact_plan,
        output_layout=output_layout,
        target=target,
    )
    if native_artifact_custody_error is not None:
        return return_after_build_diagnostics(
            _fail(native_artifact_custody_error, json_output, command="build")
        )
    logical_source_path_by_module = prepared_frontend_run_ticket.frontend_layer_execution_context.module_graph_metadata.logical_source_path_by_module
    if prepared_build_preamble.diagnostics_enabled:
        prepared_frontend_run_ticket.frontend_parallel_details[
            "closed_world_binding_fallbacks"
        ] = list(prepared_backend_ir.binding_diagnostics)
        prepared_frontend_run_ticket.frontend_parallel_details[
            "class_fact_declines"
        ] = dict(
            prepared_frontend_pipeline_bundle.integration_state.class_fact_declines
        )
        prepared_frontend_run_ticket.frontend_parallel_details[
            "static_module_cells"
        ] = prepared_backend_ir.static_cell_diagnostics
        prepared_frontend_run_ticket.frontend_parallel_details[
            "source_body_publication"
        ] = prepared_backend_ir.source_publication_counts
        lowering_inputs = (
            prepared_frontend_pipeline_bundle.integration_state.module_lowering_inputs
        )
        prepared_frontend_run_ticket.frontend_parallel_details[
            "module_lowering_inputs"
        ] = {
            module: {
                "digest": inputs.digest,
                "facts": dict(inputs.facts),
                "body_selection": (
                    inputs.body_selection.payload()
                    if inputs.body_selection is not None
                    else None
                ),
            }
            for module, inputs in lowering_inputs.items()
        }
    ir = prepared_backend_ir.ir
    function_digests = prepared_backend_ir.take_function_digests()
    if prepared_build_preamble.diagnostics_enabled:
        # Observation borrows symbolic bodies before the link consumes them.
        backend_ir_analysis_start = time.perf_counter()
        try:
            backend_ir_analysis = _backend_ir_analysis_cache._cached_backend_ir_binary_image_analysis_payload(
                project_root=prepared_build_roots.project_root,
                ir=ir,
                function_digests=function_digests,
                table=prepared_frontend_pipeline_bundle.syntax_facts,
            )
        except (OSError, ValueError, SyntaxFactsError) as exc:
            return return_after_build_diagnostics(
                _fail(
                    f"Backend IR observation failed: {exc}",
                    json_output,
                    command="build",
                )
            )
        record_binary_image_analysis(
            "backend_ir",
            backend_ir_analysis.payload,
        )
        prepared_frontend_run_ticket.frontend_parallel_details[
            "backend_ir_binary_image_analysis_cache"
        ] = {
            "hit": backend_ir_analysis.cache_hit,
            "observed_bodies": backend_ir_analysis.observed_bodies,
            "reused_bodies": backend_ir_analysis.reused_bodies,
            "key": backend_ir_analysis.cache_key[:16],
            "path": str(backend_ir_analysis.cache_path),
        }
        prepared_frontend_run_ticket.frontend_parallel_details.setdefault(
            "pipeline_stage_ms", {}
        )["backend_ir_binary_image_analysis"] = round(
            max(0.0, (time.perf_counter() - backend_ir_analysis_start) * 1000.0),
            6,
        )
    # The one addressed form of this IR every backend transport writes (HF-516).
    program = BackendIrProgram(ir, function_digests)
    required_link_features = prepared_backend_ir.required_link_features
    reference_index = prepared_backend_ir.reference_index
    stdlib_body_digests = None
    held_program = None
    if prepared_backend_ir.link_policy_deferred:
        table = prepared_frontend_pipeline_bundle.syntax_facts
        assert table is not None and link_scope is not None
        metadata = prepared_frontend_run_ticket.frontend_layer_execution_context.module_graph_metadata
        try:
            contract = resolve_backend_artifact_contract(
                target=target,
                emit_mode=output_layout.emit_mode,
            )
            projection = prepare_backend_link(
                link_scope,
                project_root=prepared_build_roots.project_root,
                program=program,
                ir=ir,
                table=table,
                target_triple=contract.target_triple,
                entry_module=resolved_build_entry.entry_module,
                stdlib_modules=_stdlib_modules(metadata),
                cache=cache,
                link_host=link_host,
            )
        except (OSError, ValueError, SyntaxFactsError) as exc:
            return return_after_build_diagnostics(
                _fail(
                    f"Backend link preparation failed: {exc}",
                    json_output,
                    command="build",
                )
            )
        if projection is None:
            reference_index = FunctionReferenceIndex.from_ir(ir)
            registry = prepared_backend_ir.module_registry
            reached = reference_index.closure(
                extra_roots=registry.init_symbols() if registry is not None else ()
            ).runtime_symbols
            call_issue = reference_index.compiled_call_closure_issue()
        else:
            reached = projection.runtime_symbols
            call_issue = projection.compiled_call_issue
            held_program = projection.held
            final_digests = program.digests
            stdlib_body_digests = tuple(
                final_digests[index] for index in projection.stdlib_body_positions
            )
            prepared_frontend_run_ticket.frontend_parallel_details[
                "backend_link_projection"
            ] = "held" if isinstance(held_program, HeldBackendProgram) else "memo"
        feature_issue = _backend_ir._reachability_feature_refusal(
            reached,
            stdlib_profile=stdlib_profile,
            facts_target=output_layout.facts_target,
        )
        if (issue := feature_issue or call_issue) is not None:
            return return_after_build_diagnostics(
                _fail(issue, json_output, command="build")
            )
        required_link_features = project_link_features(reached)
    app_export_contract_path: Path | None = None
    if prepared_backend_ir.module_registry is not None and artifacts_root is not None:
        if prepared_build_preamble.diagnostics_enabled:
            _atomic_write_json(
                Path(artifacts_root) / "module_registry.json",
                prepared_backend_ir.module_registry.registry_json_payload(),
                indent=2,
            )
        if output_layout.is_wasm:
            try:
                state = prepared_frontend_pipeline_bundle.integration_state
                app_export_contract = build_app_export_contract(
                    entry_module=resolved_build_entry.entry_module,
                    namespace=state.module_namespace_facts.get(
                        resolved_build_entry.entry_module
                    ),
                    ir=ir,
                    function_metadata={
                        symbol: {"app_callable_bindings": row["app_callable_bindings"]}
                        for symbol, row in state.function_metadata.items()
                        if "app_callable_bindings" in row
                    },
                    registry_digest=prepared_backend_ir.module_registry.digest,
                )
            except ValueError as exc:
                return return_after_build_diagnostics(
                    _fail(
                        f"Failed to derive app callable export contract: {exc}",
                        json_output,
                        command="build",
                    )
                )
            app_export_contract_path = Path(artifacts_root) / "app_export_contract.json"
            _atomic_write_json(
                app_export_contract_path,
                app_export_contract,
                indent=2,
            )
    wasm_target = is_wasm_target(target)
    runtime_stdlib_profile = (
        _runtime_features.runtime_stdlib_profile_for_required_features(
            stdlib_profile,
            required_link_features,
            # Every WASM build reads the WASI facts here, freestanding included.
            target=TargetKind.WASI if wasm_target else output_layout.facts_target,
        )
    )
    resolved_modules = frozenset(module_graph)
    backend_ir_lease: BackendIrLease | None = None

    def _ensure_backend_ir_lease() -> BackendIrLease:
        nonlocal backend_ir_lease
        if backend_ir_lease is None:
            # A one-shot emission's origin names the input it consumed.
            backend_ir_lease = _write_backend_ir_lease(
                prepared_build_roots.project_root,
                program,
                bind_input=True,
            )
            program.release_serialized_bodies()
        return backend_ir_lease

    def _cleanup_backend_ir_file_path() -> None:
        if backend_ir_lease is not None:
            with contextlib.suppress(OSError):
                backend_ir_lease.path.unlink()

    pipeline_stage_ms: dict[str, float] | None = None
    if prepared_build_preamble.diagnostics_enabled:
        pipeline_stage_ms = (
            prepared_frontend_run_ticket.frontend_parallel_details.setdefault(
                "pipeline_stage_ms", {}
            )
        )
    # Bounded builds with a required deployment link can reuse application
    # constituents. The selected deployment keeps its existing final outputs.
    wasm_application_archive = (
        output_layout.is_wasm
        and ((output_layout.linked and require_linked) or output_layout.split_runtime)
        and not output_layout.is_wasm_freestanding
        and wasm_opt_level == "bounded"
    )
    with contextlib.ExitStack() as output_scope:

        def finish_inputs() -> None:
            prepared_frontend_pipeline_bundle.module_source_catalog.validate()

        try:
            output_layout, backend_output_destination = output_scope.enter_context(
                _staged_backend_output(
                    output_layout,
                    project_root=prepared_build_roots.project_root,
                    wasm_application_archive=wasm_application_archive,
                )
            )
        except (OSError, ValueError) as exc:
            return return_after_build_diagnostics(
                _fail(
                    f"Cannot stage backend output: {exc}",
                    json_output,
                    command="build",
                )
            )
        backend_setup_start = time.perf_counter()
        prepared_backend_setup, prepared_backend_setup_error = (
            _backend_compile._prepare_backend_setup(
                is_wasm=output_layout.is_wasm,
                emit_mode=output_layout.emit_mode,
                is_wasm_freestanding=output_layout.is_wasm_freestanding,
                required_link_features=required_link_features,
                molt_root=prepared_build_roots.molt_root,
                runtime_cargo_profile=prepared_build_config.runtime_cargo_profile,
                target_triple=output_layout.target_triple,
                json_output=json_output,
                cargo_timeout=prepared_build_config.cargo_timeout,
                target=target,
                profile=profile,
                backend_cargo_profile=prepared_build_config.backend_cargo_profile,
                linked=output_layout.linked or output_layout.split_runtime,
                split_runtime=output_layout.split_runtime,
                project_root=prepared_build_roots.project_root,
                cache_dir=cache_dir,
                output_artifact=output_layout.output_artifact,
                warnings=prepared_build_preamble.warnings,
                cache=cache,
                ir=ir,
                function_digests=function_digests,
                reference_index=reference_index,
                stdlib_body_digests=stdlib_body_digests,
                entry_module=resolved_build_entry.entry_module,
                module_graph_metadata=prepared_frontend_run_ticket.frontend_layer_execution_context.module_graph_metadata,
                target_python=prepared_build_config.target_python,
                stdlib_profile=runtime_stdlib_profile,
                native_artifact_plan=native_artifact_plan,
                resolved_modules=resolved_modules,
                codegen=prepared_build_config.codegen,
                rust_cpu=prepared_build_preamble.rust_cpu,
                stage_timings_ms=pipeline_stage_ms,
                wasm_application_archive=wasm_application_archive,
            )
        )
        if pipeline_stage_ms is not None:
            pipeline_stage_ms["prepare_backend_setup"] = round(
                max(0.0, (time.perf_counter() - backend_setup_start) * 1000.0),
                6,
            )
        if prepared_backend_setup_error is not None:
            return return_after_build_diagnostics(prepared_backend_setup_error)
        assert prepared_backend_setup is not None
        if isinstance(held_program, HeldBackendProgram):
            # Cache setup is the final Python reader of the finalized bodies.
            # The held receiver already owns their complete admitted document.
            program.release_serialized_bodies()
        backend_runtime_context_start = time.perf_counter()
        prepared_backend_runtime_context, prepared_backend_runtime_error = (
            _backend_compile._prepare_backend_runtime_context(
                prepared_backend_setup=prepared_backend_setup,
                profile=profile,
                is_wasm_freestanding=output_layout.is_wasm_freestanding,
                json_output=json_output,
                runtime_cargo_profile=prepared_build_config.runtime_cargo_profile,
                cargo_timeout=prepared_build_config.cargo_timeout,
                molt_root=prepared_build_roots.molt_root,
                stdlib_profile=runtime_stdlib_profile,
                resolved_modules=resolved_modules,
                required_link_features=required_link_features,
                target_triple=output_layout.target_triple,
                native_artifact_plan=native_artifact_plan,
            )
        )
        if pipeline_stage_ms is not None:
            pipeline_stage_ms["prepare_backend_runtime_context"] = round(
                max(
                    0.0, (time.perf_counter() - backend_runtime_context_start) * 1000.0
                ),
                6,
            )
        if prepared_backend_runtime_error is not None:
            return return_after_build_diagnostics(prepared_backend_runtime_error)
        assert prepared_backend_runtime_context is not None
        if verbose and not json_output:
            print(f"Compiler product: {prepared_backend_runtime_context.backend_bin}")
            if prepared_backend_runtime_context.runtime_lib is not None:
                print(
                    f"Runtime product: {prepared_backend_runtime_context.runtime_lib}"
                )
        if fact_graph_request is not None:
            result = _factgraph.emit_pipeline_fact_graph(
                request=fact_graph_request,
                output_layout=output_layout,
                deterministic=deterministic,
                profile=profile,
                runtime_context=prepared_backend_runtime_context,
                build_config=prepared_build_config,
                build_roots=prepared_build_roots,
                build_preamble=prepared_build_preamble,
                json_output=json_output,
                verbose=verbose,
                target=target,
                entry_module=resolved_build_entry.entry_module,
                prepare_backend_dispatch=_backend_compile._prepare_backend_dispatch,
                ensure_backend_ir_file_path=lambda: _ensure_backend_ir_lease().path,
                cleanup_backend_ir_file_path=_cleanup_backend_ir_file_path,
                run_subprocess_captured_to_tempfiles=_run_subprocess_captured_to_tempfiles,
                subprocess_output_text=_subprocess_output_text,
                fail=_fail,
                emit_json=_emit_json,
                json_payload=_json_payload,
                entry_override_env=ENTRY_OVERRIDE_ENV,
                finalize_inputs=finish_inputs,
            )
            return result
        try:
            backend_compile_start = time.perf_counter()
            prepared_backend_compile, prepared_backend_compile_error = (
                _backend_compile._prepare_backend_compile(
                    capture_origin=capture_link_inputs,
                    diagnostics_enabled=prepared_build_preamble.diagnostics_enabled,
                    phase_starts=prepared_build_preamble.phase_starts,
                    cache_report=cache_report,
                    verbose=verbose,
                    json_output=json_output,
                    cache_setup=prepared_backend_runtime_context.cache_setup,
                    cache_hit=prepared_backend_runtime_context.cache_hit,
                    cache_hit_tier=prepared_backend_runtime_context.cache_hit_tier,
                    cache_key=prepared_backend_runtime_context.cache_key,
                    function_cache_key=prepared_backend_runtime_context.function_cache_key,
                    cache_path=prepared_backend_runtime_context.cache_path,
                    function_cache_path=prepared_backend_runtime_context.function_cache_path,
                    project_root=prepared_build_roots.project_root,
                    warnings=prepared_build_preamble.warnings,
                    is_wasm=output_layout.is_wasm,
                    split_runtime=output_layout.split_runtime,
                    output_artifact=output_layout.output_artifact,
                    linked=output_layout.linked or output_layout.split_runtime,
                    deterministic=deterministic,
                    profile=profile,
                    runtime_state=prepared_backend_runtime_context.runtime_state,
                    cargo_timeout=prepared_build_config.cargo_timeout,
                    molt_root=prepared_build_roots.molt_root,
                    backend_cargo_profile=prepared_build_config.backend_cargo_profile,
                    backend_timeout=prepared_build_config.backend_timeout,
                    backend_daemon_config_digest=prepared_build_preamble.backend_daemon_config_digest,
                    entry_module=resolved_build_entry.entry_module,
                    artifacts_root=artifacts_root,
                    program=program,
                    _ensure_backend_ir_lease=_ensure_backend_ir_lease,
                    held_program=held_program,
                    backend_daemon_cached=prepared_build_preamble.backend_daemon_cached,
                    backend_daemon_cache_tier=prepared_build_preamble.backend_daemon_cache_tier,
                    backend_daemon_health=prepared_build_preamble.backend_daemon_health,
                    backend_bin=prepared_backend_runtime_context.backend_bin,
                    backend_compiler_fingerprint=(
                        prepared_backend_runtime_context.backend_compiler_fingerprint
                    ),
                    codegen=prepared_build_config.codegen,
                    rust_cpu=prepared_build_preamble.rust_cpu,
                )
            )
            if pipeline_stage_ms is not None:
                pipeline_stage_ms["prepare_backend_compile"] = round(
                    max(0.0, (time.perf_counter() - backend_compile_start) * 1000.0),
                    6,
                )
        except NativeSymbolInspectionError as error:
            return return_after_build_diagnostics(
                _fail(str(error), json_output, command="build")
            )
        finally:
            if backend_ir_lease is not None:
                with contextlib.suppress(OSError):
                    backend_ir_lease.path.unlink()
        if prepared_backend_compile_error is not None:
            return return_after_build_diagnostics(prepared_backend_compile_error)
        assert prepared_backend_compile is not None
        result = _backend_output_pipeline._emit_backend_pipeline_outputs(
            prepared_build_preamble=prepared_build_preamble,
            prepared_build_roots=prepared_build_roots,
            prepared_build_config=prepared_build_config,
            resolved_build_entry=resolved_build_entry,
            output_layout=output_layout,
            validate_inputs=prepared_frontend_pipeline_bundle.module_source_catalog.validate,
            compiled_source_paths=(
                prepared_frontend_pipeline_bundle.module_source_catalog.source_paths(
                    logical_source_path_by_module.values()
                )
            ),
            backend_output_destination=backend_output_destination,
            prepared_backend_setup=prepared_backend_setup,
            prepared_backend_runtime_context=prepared_backend_runtime_context,
            prepared_backend_compile=prepared_backend_compile,
            app_export_contract_path=app_export_contract_path,
            native_artifact_plan=native_artifact_plan,
            artifacts_root=artifacts_root,
            resolved_modules=resolved_modules,
            build_diagnostics_payload=build_diagnostics_payload,
            pipeline_stage_ms=pipeline_stage_ms,
            target=target,
            deterministic=deterministic,
            trusted=trusted,
            verbose=verbose,
            require_linked=require_linked,
            capture_link_inputs=capture_link_inputs,
            wasm_opt_level=wasm_opt_level,
            precompile=precompile,
            snapshot=snapshot,
            profile=profile,
            json_output=json_output,
            stdlib_profile=runtime_stdlib_profile,
            bolt_requested=bolt_requested,
            bolt_training_cmd=bolt_training_cmd,
        )
        return result

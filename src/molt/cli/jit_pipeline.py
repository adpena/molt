"""Prepare one program for the development JIT tier (``molt build --emit jit``).

The JIT tier (HF-371, ``docs/design/dev_jit_tier.md``) prepares terminal
application bodies and uses the native stdlib archive. It links the shared
images and publishes a JIT image (``jit_image.py``) with the application and
its launch plan. The runner emits the local bodies into its own memory.
Build request resolution already admitted the cell
(``run_tier.jit_tier_refusal``).
"""

from __future__ import annotations

import os
import subprocess
from collections.abc import Mapping
from pathlib import Path
from typing import Any

from molt import input_report
from molt.durable_file_identity import StatToken
from molt.backend_environment import (
    prepare_backend_debug_artifact_dir,
    request_environment_inputs,
)
from molt.cli import backend_compile as _backend_compile
from molt.cli.backend_cache import _validate_shared_stdlib_output_for_link
from molt.cli import frontend_pipeline as _frontend_pipeline
from molt.cli import runtime_features as _runtime_features
from molt.cli.backend_ir import _PreparedBackendIR
from molt.cli.backend_diagnostics import _env_requests_backend_diagnostics
from molt.cli.backend_execution import (
    _backend_request_environment,
    _write_backend_ir_lease,
)
from molt.cli.backend_ir_transport import BackendIrProgram
from molt.cli.build_request import BuildProfile
from molt.cli.build_results import (
    _build_cache_info,
    _build_common_build_json_data,
    _emit_build_result_json,
    _report_build_products,
)
from molt.cli.command_runtime import _run_completed_command
from molt.cli.jit_image import publish_jit_image
from molt.cli.jit_runner_tool import ensure_jit_runner
from molt.cli.jit_runtime_image import (
    ensure_jit_program_data_image,
    ensure_jit_runtime_image,
    ensure_shared_stdlib_image,
    jit_runtime_image_store,
)
from molt.cli.models import (
    _PreparedBuildConfig,
    _PreparedBuildPreamble,
    _PreparedBuildRoots,
    _ResolvedBuildEntry,
)
from molt.cli.native_launch_plan import NativeLaunchPlan
from molt.cli.output import fail as _fail
from molt.cli.native_link_plan import image_generation_witness
from molt.cli.rust_cpu_policy import RustCpuPolicy
from molt.compilation_target import Target, TargetKind
from molt.default_paths import _default_molt_cache
from molt.native_target import (
    NativeArtifactKind,
    NativeTargetSpec,
    resolve_native_target_spec,
)
from molt.process_environment import ProcessEnvironment
from molt.temporary_artifacts import OwnedTemporaryDirectory


def jit_image_header(
    *,
    runtime_image: Path,
    backend_environment: Mapping[str, str],
    launch: Mapping[str, Any],
) -> dict[str, Any]:
    """The JIT image header ``runtime/molt-jit/src/image.rs`` reads."""
    return {
        "runtime_image": str(runtime_image),
        "runtime_generation": image_generation_witness(runtime_image),
        "backend_environment": dict(sorted(backend_environment.items())),
        "compiler_diagnostics": (
            "stream" if _env_requests_backend_diagnostics(os.environ) else "on_failure"
        ),
        # The runner's environment and current directory are the program's, so
        # the CLI names the cache root it resolved; the runner keeps its TIR
        # cache under it.
        "tir_cache_root": str(_default_molt_cache()),
        "launch": dict(launch),
    }


def _run_jit_pipeline(
    *,
    prepared_build_preamble: _PreparedBuildPreamble,
    prepared_build_roots: _PreparedBuildRoots,
    prepared_build_config: _PreparedBuildConfig,
    resolved_build_entry: _ResolvedBuildEntry,
    prepared_frontend_pipeline_bundle: _frontend_pipeline._PreparedFrontendPipelineBundle,
    prepared_backend_ir: _PreparedBackendIR,
    profile: BuildProfile,
    json_output: bool,
    target: Target,
    deterministic: bool,
    trusted: bool,
    stdlib_profile: str | None,
    cache: bool = True,
    cache_dir: str | None = None,
) -> int:
    output_layout = prepared_frontend_pipeline_bundle.output_layout
    native_artifact_plan = prepared_frontend_pipeline_bundle.native_artifact_plan
    module_graph = prepared_frontend_pipeline_bundle.module_graph
    # The AOT backend pipeline's one source of logical paths (HF-372).
    graph_metadata = prepared_frontend_pipeline_bundle.prepared_frontend_run_ticket.frontend_layer_execution_context.module_graph_metadata
    logical_source_path_by_module = graph_metadata.logical_source_path_by_module
    molt_root = prepared_build_roots.molt_root
    # Admit the runner first: its probe refuses a host that blocks executable
    # memory before this build builds the runtime and links its 37 MiB image.
    try:
        runner = ensure_jit_runner(
            molt_root,
            cargo_profile=prepared_build_config.backend_cargo_profile,
            rust_cpu=prepared_build_preamble.rust_cpu,
            cargo_timeout=prepared_build_config.cargo_timeout,
            json_output=json_output,
        )
    except (OSError, RuntimeError, ValueError) as exc:
        return _fail(str(exc), json_output, command="build")
    runtime_stdlib_profile = (
        _runtime_features.runtime_stdlib_profile_for_required_features(
            stdlib_profile,
            prepared_backend_ir.required_link_features,
            target=output_layout.facts_target,
        )
    )
    image = output_layout.output_artifact
    image.parent.mkdir(parents=True, exist_ok=True)
    ir = prepared_backend_ir.ir
    function_digests = prepared_backend_ir.take_function_digests()
    program = BackendIrProgram(ir, function_digests)
    native_target = (
        target
        if isinstance(target, NativeTargetSpec)
        else resolve_native_target_spec(output_layout.target_triple)
    )
    setup, setup_error = _backend_compile._prepare_backend_setup(
        is_wasm=False,
        required_link_features=prepared_backend_ir.required_link_features,
        emit_mode="bin",
        molt_root=molt_root,
        runtime_cargo_profile=prepared_build_config.runtime_cargo_profile,
        target_triple=output_layout.target_triple,
        json_output=json_output,
        cargo_timeout=prepared_build_config.cargo_timeout,
        target=TargetKind.NATIVE,
        profile=profile,
        backend_cargo_profile=prepared_build_config.backend_cargo_profile,
        linked=output_layout.linked,
        split_runtime=False,
        project_root=prepared_build_roots.project_root,
        cache_dir=cache_dir,
        output_artifact=output_layout.output_artifact.with_suffix(".jit-application.a"),
        warnings=prepared_build_preamble.warnings,
        cache=cache,
        restore_application_artifact=False,
        ir=ir,
        function_digests=function_digests,
        reference_index=prepared_backend_ir.reference_index,
        entry_module=resolved_build_entry.entry_module,
        module_graph_metadata=graph_metadata,
        target_python=prepared_build_config.target_python,
        stdlib_profile=runtime_stdlib_profile,
        native_artifact_plan=native_artifact_plan,
        resolved_modules=frozenset(module_graph),
        codegen=prepared_build_config.codegen,
        rust_cpu=prepared_build_preamble.rust_cpu,
    )
    if setup_error is not None:
        return setup_error
    assert setup is not None
    binding = setup.runtime_state.native_runtime_codegen_binding
    stdlib = setup.cache_setup
    archive = stdlib.stdlib_object_path
    if binding is None or archive is None:
        return _fail(
            "The JIT tier requires an admitted runtime and stdlib archive",
            json_output,
            command="build",
        )
    store = jit_runtime_image_store(molt_root)
    backend_operation_environment = _backend_request_environment(
        stdlib.backend_environment,
        entry_module=resolved_build_entry.entry_module,
        stdlib_object_path=archive,
        stdlib_object_cache_key=stdlib.stdlib_object_cache_key,
        stdlib_object_manifest=stdlib.stdlib_object_manifest,
        stdlib_modules_json=stdlib.stdlib_modules_json,
    )
    plan = NativeLaunchPlan.for_program(
        resolved_capability_policy=prepared_build_config.resolved_capability_policy,
        compiled_source_paths=(
            prepared_frontend_pipeline_bundle.module_source_catalog.source_paths(
                logical_source_path_by_module.values()
            )
        ),
    )
    try:
        # The published program must be the one these sources lowered to.
        prepared_frontend_pipeline_bundle.module_source_catalog.validate()
        # The image's later runner writes backend scratch. Bind it while the
        # full selection still carries artifact/storage ownership inputs;
        # request_environment_inputs intentionally omits those host settings.
        prepare_backend_debug_artifact_dir(backend_operation_environment)
        with OwnedTemporaryDirectory.for_publication(
            image, purpose="jit-prepare"
        ) as scratch:
            stage = Path(scratch)
            lease = _write_backend_ir_lease(prepared_build_roots.project_root, program)
            program.release_serialized_bodies()
            prepared = stage / "program.msgpack"
            try:
                process = _run_completed_command(
                    [
                        str(setup.backend_bin),
                        "--ir-file",
                        str(lease.path),
                        "--ir-format",
                        "msgpack",
                        "--native-output-kind",
                        "archive",
                        "--target-triple",
                        native_target.triple,
                        "--prepare-jit-application",
                        str(stage),
                        "--output",
                        str(prepared),
                    ],
                    env=ProcessEnvironment(backend_operation_environment),
                    cwd=prepared_build_roots.project_root,
                    capture_output=True,
                    timeout=prepared_build_config.backend_timeout,
                    memory_guard_prefix="MOLT_BUILD",
                )
            finally:
                lease.path.unlink(missing_ok=True)
            if process.returncode:
                raise ValueError(f"JIT stdlib preparation failed: {process.stderr}")
            _validate_shared_stdlib_output_for_link(
                archive,
                stdlib_object_cache_key=stdlib.stdlib_object_cache_key,
                stdlib_object_manifest=stdlib.stdlib_object_manifest,
                stdlib_modules=stdlib.stdlib_modules,
                target_triple=native_target.triple,
            )
            share = stage / "program_storage.o"
            runtime_image = ensure_jit_runtime_image(
                store=store,
                binding=binding,
                target=native_target,
                sysroot_path=prepared_build_roots.sysroot_path,
                profile=profile,
                link_timeout=prepared_build_config.link_timeout,
            )
            stdlib_image = ensure_shared_stdlib_image(
                stdlib_archive=archive,
                program_artifact=share,
                program_kind=NativeArtifactKind.OBJECT,
                runtime_image=runtime_image,
                target=native_target,
                sysroot_path=prepared_build_roots.sysroot_path,
                profile=profile,
                link_timeout=prepared_build_config.link_timeout,
            )
            program_data = ensure_jit_program_data_image(
                store=store,
                program_storage=share,
                target=native_target,
                sysroot_path=prepared_build_roots.sysroot_path,
                profile=profile,
                link_timeout=prepared_build_config.link_timeout,
            )
            header = jit_image_header(
                runtime_image=runtime_image,
                backend_environment=request_environment_inputs(
                    backend_operation_environment
                ),
                launch=plan.image_header_payload(),
            )
            header["shared_stdlib"] = {
                "stdlib_image": str(stdlib_image.path),
                "stdlib_generation": image_generation_witness(stdlib_image.path),
                "program_data": str(program_data),
                "program_data_generation": image_generation_witness(program_data),
            }
            products = {
                "jit_image": image,
                "runner": runner,
                "runtime_image": runtime_image,
                "stdlib_image": stdlib_image.path,
                "program_data": program_data,
                "callable_symbols": binding.callable_symbols.path,
            }
            tokens: dict[Path, StatToken] = {}
            for path in products.values():
                if path != image:
                    token = input_report.stat_token(path)
                    if token is None:
                        raise ValueError(f"Unstable JIT launch product {path}")
                    tokens[path] = token
            prepared_frontend_pipeline_bundle.module_source_catalog.validate()
            tokens[image] = publish_jit_image(
                image, runner=runner, header=header, program=prepared
            )
    except (OSError, RuntimeError, ValueError, subprocess.TimeoutExpired) as exc:
        return _fail(
            f"Cannot publish the JIT image: {exc}", json_output, command="build"
        )
    data = _build_common_build_json_data(
        target=target,
        target_triple=output_layout.target_triple,
        source_path=resolved_build_entry.source_path,
        output=image,
        deterministic=deterministic,
        trusted=trusted,
        resolved_capability_policy=prepared_build_config.resolved_capability_policy,
        capabilities_source=prepared_build_config.capabilities_source,
        sysroot_path=prepared_build_roots.sysroot_path,
        cache_info=_build_cache_info(enabled=cache, hit=False),
        emit_mode=output_layout.emit_mode,
        profile=profile,
        native_arch_perf_enabled=(
            prepared_build_preamble.rust_cpu is RustCpuPolicy.NATIVE
        ),
    )
    data["consumer_output"] = str(image)
    data["messages"] = [f"Prepared JIT image {image}"]
    data["artifacts"] = {role: str(path) for role, path in products.items()}
    data["build_products"] = _report_build_products(
        image, image, data["artifacts"], publication_tokens=tokens
    )
    return _emit_build_result_json(
        data=data,
        warnings=prepared_build_preamble.warnings,
        json_output=json_output,
        returncode=0,
        diagnostics_error=None,
    )

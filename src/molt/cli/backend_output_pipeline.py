from __future__ import annotations

from molt.compilation_target import target_name

from molt.compilation_target import Target

import os
import subprocess
from pathlib import Path
from dataclasses import replace
import time
from typing import Any, Callable

from molt import file_publication
from molt.cli.jit_runtime_image import ensure_jit_runtime_image, jit_runtime_image_store
from molt.cli import link_pipeline as _link_pipeline
from molt.cli import non_native_output as _non_native_output
from molt.cli import wasm_toolchain
from molt.cli.backend_artifact_contract import BackendArtifactKind
from molt.cli.link_fingerprints import FinalLinkReceiptRequest
from molt.cli.build_diagnostics import (
    _emit_build_diagnostics_for_result,
)
from molt.cli.build_results import (
    _emit_native_link_result,
    _observed_build_toolchain,
    _emit_non_native_build_result,
)
from molt.cli.config_resolution import DEFAULT_RUNTIME_STDLIB_PROFILE
from molt.cli.rust_cpu_policy import RustCpuPolicy
from molt.cli.build_request import BuildProfile
from molt.cli.models import (
    _ExternalPackageNativeArtifactPlan,
    _PreparedBackendCompile,
    _PreparedBackendRuntimeContext,
    _PreparedBackendSetup,
    _PreparedBuildConfig,
    _PreparedBuildPreamble,
    _PreparedBuildRoots,
    _ResolvedBuildEntry,
)
from molt.cli.build_output_layout import _BuildOutputLayout
from molt.cli.native_toolchain import _run_bolt_post_link
from molt.cli.output import fail as _fail
from molt.cli.runtime_native_build import _ensure_native_runtime_lib_ready_before_link
from molt.cli.source_extension_link_requirements import (
    SourceExtensionLinkRequirements,
)
from molt.cli.stdlib_c_archive import ensure_stdlib_c_archive
from molt.toolchain_identity import executable_content_identity


def _emit_backend_pipeline_outputs(
    *,
    prepared_build_preamble: _PreparedBuildPreamble,
    prepared_build_roots: _PreparedBuildRoots,
    prepared_build_config: _PreparedBuildConfig,
    resolved_build_entry: _ResolvedBuildEntry,
    output_layout: _BuildOutputLayout,
    backend_output_destination: Path | None,
    validate_inputs: Callable[[], None],
    compiled_source_paths: tuple[str, ...],
    prepared_backend_setup: _PreparedBackendSetup,
    prepared_backend_runtime_context: _PreparedBackendRuntimeContext,
    prepared_backend_compile: _PreparedBackendCompile,
    app_export_contract_path: Path | None,
    native_artifact_plan: _ExternalPackageNativeArtifactPlan,
    artifacts_root: Path,
    resolved_modules: frozenset[str],
    build_diagnostics_payload: Callable[[], tuple[dict[str, Any] | None, Path | None]],
    pipeline_stage_ms: dict[str, float] | None,
    target: Target,
    deterministic: bool,
    trusted: bool,
    verbose: bool,
    require_linked: bool,
    capture_link_inputs: bool = False,
    wasm_opt_level: str | None = "Oz",
    precompile: bool = False,
    snapshot: bool = False,
    profile: BuildProfile = "dev",
    json_output: bool = False,
    stdlib_profile: str | None = DEFAULT_RUNTIME_STDLIB_PROFILE,
    bolt_requested: bool = False,
    bolt_training_cmd: str | None = None,
) -> int:
    # These are resolved producer selections, not ambient labels. Native runtime
    # bytes are admitted under this exact profile before link; WASM separately
    # resolves its backend-specific artifact profile. Loaded-daemon attestation
    # remains unknown in the publication observation.
    from molt.cli.runtime_wasm_build_policy import _resolve_wasm_cargo_profile

    selected_profiles = {
        "backend": prepared_backend_setup.backend,
        "guest_profile": profile,
        "compiler_profile": prepared_build_config.backend_cargo_profile,
        "runtime_profile": (
            _resolve_wasm_cargo_profile(prepared_build_config.runtime_cargo_profile)
            if output_layout.is_wasm
            else prepared_build_config.runtime_cargo_profile
        ),
        "target": target_name(target),
    }
    runtime_state = prepared_backend_runtime_context.runtime_state
    ensure_runtime_wasm_both = prepared_backend_runtime_context.ensure_runtime_wasm_both
    cache = prepared_backend_compile.cache_enabled
    cache_hit = prepared_backend_compile.cache_hit
    cache_key = prepared_backend_runtime_context.cache_key
    function_cache_key = prepared_backend_runtime_context.function_cache_key
    cache_path = prepared_backend_runtime_context.cache_path
    function_cache_path = prepared_backend_runtime_context.function_cache_path
    cache_hit_tier = prepared_backend_compile.cache_hit_tier
    backend_daemon_cached = prepared_backend_compile.backend_daemon_cached
    backend_daemon_cache_tier = prepared_backend_compile.backend_daemon_cache_tier
    backend_daemon_config_digest = prepared_backend_compile.backend_daemon_config_digest

    backend_observation = prepared_backend_setup.cache_setup.backend_binary_observation

    def snapshot_build_diagnostics() -> tuple[dict[str, Any] | None, Path | None]:
        if not prepared_build_preamble.diagnostics_enabled:
            return None, None
        diagnostics_payload, diagnostics_path = build_diagnostics_payload()
        if diagnostics_payload is not None:
            diagnostics_payload["compiler"] = {
                "path": str(prepared_backend_runtime_context.backend_bin),
                **executable_content_identity(
                    prepared_backend_runtime_context.backend_bin,
                    label="selected compiler diagnostics",
                    observed=backend_observation,
                ),
                "cargo_profile": prepared_build_config.backend_cargo_profile,
                "fingerprint": prepared_backend_runtime_context.backend_compiler_fingerprint,
            }
            diagnostics_payload["program"] = dict(selected_profiles)
            from molt.cli.installed_runtime import installed_runtime_selection

            wasm_binding = runtime_state.runtime_wasm_codegen_binding
            diagnostics_payload["installed_runtime_selection"] = (
                installed_runtime_selection(
                    prepared_build_roots.project_root,
                    native=runtime_state.installed_native_admission,
                    wasm=wasm_binding.generation if wasm_binding is not None else None,
                )
            )
        return diagnostics_payload, diagnostics_path

    def return_after_build_diagnostics(result: int) -> int:
        return _emit_build_diagnostics_for_result(
            result,
            diagnostics_enabled=prepared_build_preamble.diagnostics_enabled,
            build_diagnostics_payload=snapshot_build_diagnostics,
            json_output=json_output,
            verbosity=prepared_build_preamble.resolved_diagnostics_verbosity,
        )

    if output_layout.is_wasm:
        wasm_linker = None
        validation = prepared_backend_compile.output_validation
        contract = prepared_backend_setup.cache_setup.artifact_contract
        archive = contract.kind is BackendArtifactKind.WASM_ARCHIVE
        try:
            if (
                backend_output_destination is None
                or not file_publication.is_owned_staged_file_path(
                    output_layout.output_artifact,
                    backend_output_destination,
                    purpose="backend-output",
                    suffix=(
                        contract.suffix
                        if archive
                        else (backend_output_destination.suffix or ".o")
                    ),
                )
            ):
                raise ValueError("backend output has no publication stage")
            if archive:
                if (
                    validation is None
                    or validation.contract.kind is not BackendArtifactKind.WASM_ARCHIVE
                ):
                    raise ValueError(
                        "WASM application archive has no backend validation"
                    )
                wasm_linker = wasm_toolchain.observe_wasm_linker(
                    prepared_build_roots.molt_root
                )
                merge_start = time.perf_counter()
                validation = _non_native_output._merge_wasm_application_archive(
                    output_layout.output_artifact,
                    public_name=backend_output_destination.name,
                    validation=validation,
                    emission_origin=prepared_backend_compile.backend_emission_origin,
                    linker=wasm_linker,
                )
                if pipeline_stage_ms is not None:
                    pipeline_stage_ms["wasm_application_archive_merge"] = (
                        time.perf_counter() - merge_start
                    ) * 1000.0
            validate_inputs()
            file_publication.durable_replace(
                output_layout.output_artifact, backend_output_destination
            )
        except (OSError, ValueError) as exc:
            return return_after_build_diagnostics(
                _fail(
                    f"Cannot publish backend output: {exc}",
                    json_output,
                    command="build",
                )
            )
        output_layout = replace(
            output_layout, output_artifact=backend_output_destination
        )
        wasm_facts_scanner: Path | None = None
        if output_layout.is_wasm and (
            output_layout.linked or output_layout.split_runtime
        ):
            from molt.cli.wasm_facts_tool import ensure_wasm_facts_tool

            try:
                wasm_facts_scanner = ensure_wasm_facts_tool(
                    prepared_build_roots.molt_root,
                    env=os.environ,
                )
            except (OSError, ValueError) as exc:
                return return_after_build_diagnostics(
                    _fail(
                        f"Cannot admit WASM inspection tool: {exc}",
                        json_output,
                        command="build",
                    )
                )
        prepared_non_native_result, prepared_non_native_result_error = (
            _non_native_output._prepare_non_native_build_result(
                is_wasm=output_layout.is_wasm,
                is_wasm_freestanding=output_layout.is_wasm_freestanding,
                wasm_opt_level=wasm_opt_level,
                linked=output_layout.linked,
                require_linked=require_linked,
                capture_link_inputs=capture_link_inputs,
                emission_origin=prepared_backend_compile.backend_emission_origin,
                output_validation=validation,
                wasm_linker=wasm_linker,
                compiler_cache_path=cache_path if cache else None,
                linked_output_path=output_layout.linked_output_path,
                output_artifact=output_layout.output_artifact,
                json_output=json_output,
                resolved_capability_policy=(
                    prepared_build_config.resolved_capability_policy
                ),
                runtime_state=runtime_state,
                ensure_runtime_wasm_both=ensure_runtime_wasm_both,
                runtime_cargo_profile=prepared_build_config.runtime_cargo_profile,
                molt_root=prepared_build_roots.molt_root,
                project_root=prepared_build_roots.project_root,
                profile=profile,
                warnings=prepared_build_preamble.warnings,
                precompile=precompile,
                split_runtime=output_layout.split_runtime,
                native_artifact_plan=native_artifact_plan,
                artifacts_root=artifacts_root,
                stage_timings_ms=pipeline_stage_ms,
                phase_starts=prepared_build_preamble.phase_starts,
                wasm_facts_scanner=wasm_facts_scanner,
                app_export_contract_path=app_export_contract_path,
                stdlib_archive=(
                    prepared_backend_setup.cache_setup.stdlib_object_path
                    if output_layout.is_wasm
                    else None
                ),
                validate_inputs=validate_inputs,
            )
        )
        if prepared_non_native_result_error is not None:
            return return_after_build_diagnostics(prepared_non_native_result_error)
        assert prepared_non_native_result is not None

        # -- Snapshot metadata-template generation ---------------------------
        if snapshot and output_layout.is_wasm:
            try:
                _non_native_output._generate_snapshot_header(
                    output_wasm=prepared_non_native_result.primary_output,
                    target_profile=target_name(target),
                    resolved_capability_policy=prepared_build_config.resolved_capability_policy,
                    verbose=verbose,
                )
            except (OSError, ValueError) as exc:
                return return_after_build_diagnostics(
                    _fail(
                        f"Cannot generate WASM snapshot metadata: {exc}",
                        json_output,
                        command="build",
                    )
                )
            prepared_non_native_result.success_messages.append(
                f"Snapshot metadata template (non-restorable): {prepared_non_native_result.primary_output.parent / 'molt.snapshot.json'}"
            )
        # -- End snapshot metadata-template generation -----------------------

        return _emit_non_native_build_result(
            output=prepared_non_native_result.primary_output,
            consumer_output=prepared_non_native_result.consumer_output,
            bundle_root=prepared_non_native_result.bundle_root,
            cache=cache,
            cache_hit=cache_hit,
            cache_key=cache_key,
            function_cache_key=function_cache_key,
            cache_path=cache_path,
            function_cache_path=function_cache_path,
            cache_hit_tier=cache_hit_tier,
            backend_daemon_cached=backend_daemon_cached,
            backend_daemon_cache_tier=backend_daemon_cache_tier,
            backend_daemon_config_digest=backend_daemon_config_digest,
            target=target,
            target_triple=output_layout.target_triple,
            source_path=resolved_build_entry.source_path,
            deterministic=deterministic,
            trusted=trusted,
            resolved_capability_policy=prepared_build_config.resolved_capability_policy,
            capabilities_source=prepared_build_config.capabilities_source,
            sysroot_path=prepared_build_roots.sysroot_path,
            emit_mode=output_layout.emit_mode,
            profile=profile,
            native_arch_perf_enabled=(
                prepared_build_preamble.rust_cpu is RustCpuPolicy.NATIVE
            ),
            diagnostics_enabled=prepared_build_preamble.diagnostics_enabled,
            build_diagnostics_payload=snapshot_build_diagnostics,
            pgo_profile_payload=prepared_build_config.pgo_profile_payload,
            runtime_feedback_payload=prepared_build_config.runtime_feedback_payload,
            emit_ir_path=output_layout.emit_ir_path,
            warnings=prepared_build_preamble.warnings,
            json_output=json_output,
            resolved_diagnostics_verbosity=prepared_build_preamble.resolved_diagnostics_verbosity,
            extra_fields={
                **prepared_non_native_result.extra_fields,
                "observed_toolchain": _observed_build_toolchain(
                    backend_bin=prepared_backend_runtime_context.backend_bin,
                    backend_binary_observation=backend_observation,
                    selected_profiles=selected_profiles,
                    emission_origin=prepared_backend_compile.backend_emission_origin,
                    link_input_observation=prepared_non_native_result.link_input_observation,
                    runtime_lib=None,  # No verified runtime artifact binding for this lane.
                    output=prepared_non_native_result.primary_output,
                ),
            },
            artifacts=prepared_non_native_result.artifacts,
            published_products=prepared_non_native_result.published_products,
            publication_tokens=prepared_non_native_result.publication_tokens,
            success_messages=prepared_non_native_result.success_messages,
            finalize_inputs=validate_inputs,
        )

    native_target = prepared_backend_setup.cache_setup.artifact_contract.native_target
    assert native_target is not None

    if not _ensure_native_runtime_lib_ready_before_link(
        prepared_backend_runtime_context.runtime_state,
        target_triple=native_target.cargo_target,
        json_output=json_output,
        runtime_cargo_profile=prepared_build_config.runtime_cargo_profile,
        molt_root=prepared_build_roots.molt_root,
        cargo_timeout=prepared_build_config.cargo_timeout,
        diagnostics_enabled=prepared_build_preamble.diagnostics_enabled,
        phase_starts=prepared_build_preamble.phase_starts,
        stdlib_profile=stdlib_profile,
        resolved_modules=resolved_modules,
    ):
        failure = (
            prepared_backend_runtime_context.runtime_state.native_runtime_build_failure
        )
        return return_after_build_diagnostics(
            _fail(
                failure.summary
                if failure is not None
                else "Native runtime admission failed",
                json_output,
                command="build",
                data={"runtime_build_failure": failure.json_payload()}
                if failure is not None
                else None,
            )
        )

    if output_layout.emit_mode == "obj":
        if prepared_build_preamble.diagnostics_enabled:
            prepared_build_preamble.phase_starts["seal"] = time.perf_counter()
        if (
            backend_output_destination is None
            or not file_publication.is_owned_staged_file_path(
                output_layout.output_artifact,
                backend_output_destination,
                purpose="backend-output",
                suffix=backend_output_destination.suffix or ".o",
            )
        ):
            return return_after_build_diagnostics(
                _fail(
                    "Native object output has no publication stage",
                    json_output,
                    command="build",
                )
            )
        prepared_object_output, prepared_object_error = (
            _link_pipeline._prepare_native_object_artifact(
                output_artifact=output_layout.output_artifact,
                stdlib_obj_path=prepared_backend_setup.cache_setup.stdlib_object_path,
                json_output=json_output,
                target=native_target,
            )
        )
        if prepared_object_error is not None:
            return return_after_build_diagnostics(prepared_object_error)
        assert prepared_object_output is not None
        try:
            binding = runtime_state.native_runtime_codegen_binding
            if (
                binding is None
                or runtime_state.runtime_lib != binding.runtime_lib
                or runtime_state.native_runtime_build_identity != binding.build_identity
            ):
                raise ValueError("native object lost its runtime codegen binding")
            binding.verify()
        except (OSError, ValueError) as exc:
            runtime_state.revoke_native_runtime_admission()
            return return_after_build_diagnostics(
                _fail(
                    f"Native runtime changed during object codegen: {exc}",
                    json_output,
                    command="build",
                )
            )
        try:
            validate_inputs()
            file_publication.durable_replace(
                prepared_object_output, backend_output_destination
            )
        except (OSError, ValueError) as exc:
            return return_after_build_diagnostics(
                _fail(
                    f"Cannot publish native object output: {exc}",
                    json_output,
                    command="build",
                )
            )
        prepared_object_output = backend_output_destination
        return _emit_non_native_build_result(
            output=prepared_object_output,
            consumer_output=prepared_object_output,
            bundle_root=None,
            cache=cache,
            cache_hit=cache_hit,
            cache_key=cache_key,
            function_cache_key=function_cache_key,
            cache_path=cache_path,
            function_cache_path=function_cache_path,
            cache_hit_tier=cache_hit_tier,
            backend_daemon_cached=backend_daemon_cached,
            backend_daemon_cache_tier=backend_daemon_cache_tier,
            backend_daemon_config_digest=backend_daemon_config_digest,
            target=target,
            target_triple=output_layout.target_triple,
            source_path=resolved_build_entry.source_path,
            deterministic=deterministic,
            trusted=trusted,
            resolved_capability_policy=prepared_build_config.resolved_capability_policy,
            capabilities_source=prepared_build_config.capabilities_source,
            sysroot_path=prepared_build_roots.sysroot_path,
            emit_mode=output_layout.emit_mode,
            profile=profile,
            native_arch_perf_enabled=(
                prepared_build_preamble.rust_cpu is RustCpuPolicy.NATIVE
            ),
            diagnostics_enabled=prepared_build_preamble.diagnostics_enabled,
            build_diagnostics_payload=snapshot_build_diagnostics,
            pgo_profile_payload=prepared_build_config.pgo_profile_payload,
            runtime_feedback_payload=prepared_build_config.runtime_feedback_payload,
            emit_ir_path=output_layout.emit_ir_path,
            warnings=prepared_build_preamble.warnings,
            json_output=json_output,
            resolved_diagnostics_verbosity=prepared_build_preamble.resolved_diagnostics_verbosity,
            extra_fields={
                "observed_toolchain": _observed_build_toolchain(
                    backend_bin=prepared_backend_runtime_context.backend_bin,
                    backend_binary_observation=backend_observation,
                    selected_profiles=selected_profiles,
                    emission_origin=prepared_backend_compile.backend_emission_origin,
                    runtime_lib=None,
                    output=prepared_object_output,
                )
            },
            artifacts={"object": str(prepared_object_output)},
            success_messages=[f"Successfully built {prepared_object_output}"],
            finalize_inputs=validate_inputs,
        )

    stdlib_link_obj_path = prepared_backend_setup.cache_setup.stdlib_object_path

    runtime_codegen_binding = (
        prepared_backend_runtime_context.runtime_state.native_runtime_codegen_binding
    )
    assert runtime_codegen_binding is not None
    runtime_image: Path | None = None
    if not capture_link_inputs and _link_pipeline._links_shared_runtime_image(
        profile=profile,
        target=native_target,
        external_native_artifacts=native_artifact_plan.links_native_code,
        bolt_requested=bolt_requested,
    ):
        try:
            runtime_image = ensure_jit_runtime_image(
                store=jit_runtime_image_store(prepared_build_roots.molt_root),
                binding=runtime_codegen_binding,
                target=native_target,
                sysroot_path=prepared_build_roots.sysroot_path,
                profile=profile,
                link_timeout=prepared_build_config.link_timeout,
            )
        except (OSError, RuntimeError, ValueError) as exc:
            prepared_backend_runtime_context.runtime_state.revoke_native_runtime_admission()
            return return_after_build_diagnostics(
                _fail(f"Shared runtime image: {exc}", json_output, command="build")
            )
    pinned_c: tuple[SourceExtensionLinkRequirements, ...] = ()
    if native_artifact_plan.pinned_c is not None:
        try:
            pinned_c = (
                ensure_stdlib_c_archive(
                    native_artifact_plan.pinned_c,
                    project_root=prepared_build_roots.molt_root,
                    target=native_target,
                    cargo_profile=prepared_build_config.runtime_cargo_profile,
                    cargo_timeout=prepared_build_config.cargo_timeout,
                    json_output=json_output,
                ),
            )
        except (OSError, RuntimeError, ValueError, subprocess.SubprocessError) as exc:
            prepared_backend_runtime_context.runtime_state.revoke_native_runtime_admission()
            return return_after_build_diagnostics(
                _fail(
                    f"Standard library C archive: {exc}", json_output, command="build"
                )
            )
    prepared_native_link, prepared_native_link_error = (
        _link_pipeline._prepare_native_link(
            output_artifact=output_layout.output_artifact,
            resolved_capability_policy=prepared_build_config.resolved_capability_policy,
            artifacts_root=artifacts_root,
            json_output=json_output,
            output_binary=output_layout.output_binary,
            runtime_codegen_binding=runtime_codegen_binding,
            target=native_target,
            sysroot_path=prepared_build_roots.sysroot_path,
            profile=profile,
            project_root=prepared_build_roots.project_root,
            diagnostics_enabled=prepared_build_preamble.diagnostics_enabled,
            phase_starts=prepared_build_preamble.phase_starts,
            link_timeout=prepared_build_config.link_timeout,
            warnings=prepared_build_preamble.warnings,
            stdlib_obj_path=stdlib_link_obj_path,
            stdlib_object_cache_key=prepared_backend_setup.cache_setup.stdlib_object_cache_key,
            stdlib_object_manifest=prepared_backend_setup.cache_setup.stdlib_object_manifest,
            stdlib_modules=prepared_backend_setup.cache_setup.stdlib_modules,
            native_artifact_plan=native_artifact_plan,
            compiled_source_paths=compiled_source_paths,
            bolt_requested=bolt_requested,
            capture_link_inputs=capture_link_inputs,
            emission_origin=prepared_backend_compile.backend_emission_origin,
            compiler_cache_path=cache_path if cache else None,
            stdlib_cache_path=prepared_backend_setup.cache_setup.stdlib_cache_entry_path
            if cache
            else None,
            runtime_image=runtime_image,
            pinned_c=pinned_c,
        )
    )
    if prepared_native_link_error is not None:
        prepared_backend_runtime_context.runtime_state.revoke_native_runtime_admission()
        return return_after_build_diagnostics(prepared_native_link_error)
    assert prepared_native_link is not None
    if prepared_build_preamble.diagnostics_enabled:
        prepared_build_preamble.phase_starts["seal"] = time.perf_counter()
    if bolt_requested and prepared_native_link.link_process.returncode == 0:
        bolt_rc = _run_bolt_post_link(
            bolt_requested=True,
            bolt_training_cmd=bolt_training_cmd,
            target=target,
            input_binary=str(prepared_native_link.link_output),
            output=str(prepared_native_link.output_binary),
            out_dir=None,
            build_rc=0,
            json_output=json_output,
            receipt=FinalLinkReceiptRequest.from_fingerprint(
                prepared_native_link.link_fingerprint_path,
                prepared_native_link.link_fingerprint,
            ),
            link_selection=prepared_native_link.link_selection,
            link_input_artifacts=prepared_native_link.link_input_artifacts,
            validate_inputs=validate_inputs,
        )
        if bolt_rc != 0:
            return return_after_build_diagnostics(
                _fail(
                    "BOLT post-link optimization failed",
                    json_output,
                    command="build",
                )
            )
    return _emit_native_link_result(
        emission_origin=prepared_backend_compile.backend_emission_origin,
        selected_profiles=selected_profiles,
        backend_bin=prepared_backend_runtime_context.backend_bin,
        backend_binary_observation=backend_observation,
        link_process=prepared_native_link.link_process,
        link_skipped=prepared_native_link.link_skipped,
        link_fingerprint=prepared_native_link.link_fingerprint,
        link_fingerprint_path=prepared_native_link.link_fingerprint_path,
        cache=cache,
        cache_hit=cache_hit,
        cache_key=cache_key,
        function_cache_key=function_cache_key,
        cache_path=cache_path,
        function_cache_path=function_cache_path,
        cache_hit_tier=cache_hit_tier,
        backend_daemon_cached=backend_daemon_cached,
        backend_daemon_cache_tier=backend_daemon_cache_tier,
        backend_daemon_config_digest=backend_daemon_config_digest,
        target=target,
        target_triple=output_layout.target_triple,
        source_path=resolved_build_entry.source_path,
        output_binary=prepared_native_link.output_binary,
        link_candidate=(
            prepared_native_link.output_binary
            if bolt_requested
            else prepared_native_link.link_output
        ),
        deterministic=deterministic,
        trusted=trusted,
        resolved_capability_policy=prepared_build_config.resolved_capability_policy,
        capabilities_source=prepared_build_config.capabilities_source,
        sysroot_path=prepared_build_roots.sysroot_path,
        emit_mode=output_layout.emit_mode,
        profile=profile,
        native_arch_perf_enabled=(
            prepared_build_preamble.rust_cpu is RustCpuPolicy.NATIVE
        ),
        output_obj=prepared_native_link.output_obj,
        stub_path=prepared_native_link.stub_path,
        runtime_lib=prepared_native_link.runtime_lib,
        runtime_features=runtime_codegen_binding.build_identity.runtime_features,
        external_native_artifacts=prepared_native_link.external_native_artifacts,
        diagnostics_enabled=prepared_build_preamble.diagnostics_enabled,
        build_diagnostics_payload=snapshot_build_diagnostics,
        pgo_profile_payload=prepared_build_config.pgo_profile_payload,
        runtime_feedback_payload=prepared_build_config.runtime_feedback_payload,
        emit_ir_path=output_layout.emit_ir_path,
        stdlib_obj_path=stdlib_link_obj_path,
        warnings=prepared_build_preamble.warnings,
        json_output=json_output,
        resolved_diagnostics_verbosity=prepared_build_preamble.resolved_diagnostics_verbosity,
        strip_after_link=prepared_native_link.strip_after_link,
        link_selection=prepared_native_link.link_selection,
        link_input_artifacts=prepared_native_link.link_input_artifacts,
        link_input_observation=prepared_native_link.link_input_observation,
        shared_images=prepared_native_link.shared_images,
        reused_binary_token=prepared_native_link.reused_binary_token,
        reported_link_inputs=prepared_native_link.reported_link_inputs,
        validate_inputs=validate_inputs,
        finalize_inputs=validate_inputs,
    )

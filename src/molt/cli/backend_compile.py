from __future__ import annotations

from molt.backend_protocol import BackendEmissionOrigin, validate_emission_scope

from molt.compilation_target import target_name
from molt.default_paths import lock_stripe

from molt.compilation_target import Target

import os
import subprocess
import sys
import time
from contextlib import nullcontext, ExitStack
from dataclasses import dataclass
from functools import partial
from pathlib import Path
from typing import TYPE_CHECKING, Any, Callable, ContextManager, Literal, Mapping

from molt.backend_environment import (
    CodegenSelection,
    backend_output_requested,
    prepare_backend_debug_artifact_dir,
)
from molt.backend_daemon_custody import BackendDaemonSlotDigest
from molt.backend_executable_names import CodegenBackend
from molt.backend_protocol import BACKEND_IR_LEASE_FORMAT
from molt.cli import backend_binary as _backend_binary
from molt.cli import backend_cache_setup as _backend_cache_setup
from molt.cli import factgraph as _factgraph
from molt.cli.function_references import FunctionReferenceIndex
from molt.cli.link_preparation import HeldBackendProgram
from molt.cli.syntax_facts import SyntaxFactsError
from molt.cli.backend_artifact_contract import (
    resolve_backend_artifact_contract,
)
from molt.cli.backend_ir_transport import BackendIrLease, BackendIrProgram
from molt.cli.backend_artifact_contract import BackendArtifactValidation
from molt.cli.backend_cache import (
    _artifact_sync_state_path,
    _backend_daemon_output_sync,
    _read_artifact_sync_state,
    _stage_backend_output_and_caches,
    _temporary_backend_output_path,
    _try_cached_backend_candidates,
)
from molt.cli.backend_daemon_config import _backend_daemon_enabled
from molt.cli.backend_daemon_logs import (
    _backend_daemon_log_mark,
    _backend_daemon_log_since,
)
from molt.cli.backend_daemon_startup import _backend_daemon_start_timeout
from molt.cli.backend_execution import (
    _backend_bin_path,
    _backend_daemon_config_digest,
    _backend_daemon_slot_digest,
    _backend_request_environment,
    _backend_environment_with_compiler_fingerprint,
    _backend_daemon_identity_path,
    _backend_daemon_log_path,
    _backend_daemon_retryable_error,
    _backend_daemon_socket_path,
    _backend_features_for_target,
    _backend_daemon_compile_request_bytes,
    _compile_with_backend_daemon,
    _read_backend_daemon_identity,
    _start_backend_daemon,
)
from molt.cli.build_locks import BuildLockAcquisitionError, _build_lock
from molt.cli.cargo_execution import _CargoPreparation
from molt.cli.command_runtime import _run_subprocess_captured_to_tempfiles
from molt.cli.compiler_identity import CompilerIdentityError
from molt.cli.config_resolution import (
    DEFAULT_RUNTIME_STDLIB_PROFILE,
)
from molt.cli.installed_runtime_contract import InstalledRuntimeError
from molt.cli.build_request import BuildProfile
from molt.cli.models import (
    _EMPTY_EXTERNAL_PACKAGE_NATIVE_ARTIFACT_PLAN,
    _BackendCacheSetup,
    _CliFailure,
    _ExternalPackageNativeArtifactPlan,
    _ModuleGraphMetadata,
    _PreparedBackendCompile,
    _PreparedBackendRuntimeContext,
    _PreparedBackendSetup,
    _RuntimeArtifactState,
)
from molt.native_target import NativeArtifactKind
from molt.cli.native_symbol_inspection import (
    NativeSymbolInspectionError,
)
from molt.cli.output import (
    fail as _fail,
)
from molt.cli.output import (
    subprocess_output_text as _subprocess_output_text,
)
from molt.cli.runtime_build import _initialize_runtime_artifact_state
from molt.cli.runtime_callable_symbols import (
    _stage_runtime_callable_symbols_for_native_codegen,
    wasm_runtime_callable_binding,
)
from molt.cli.runtime_features import SOURCE_EXTENSION_RUNTIME_FEATURES
from molt.cli.runtime_native_build import _maybe_start_native_runtime_lib_ready_async
from molt.cli.runtime_cargo_plan import RuntimeCargoPlan
from molt.cli.runtime_native_codegen import (
    RuntimeCallableBinding,
    native_runtime_codegen_environment,
)
from molt.cli.runtime_wasm_build_policy import runtime_wasm_simd_policy
from molt.cli.runtime_wasm_generation import RuntimeWasmCodegenUse
from molt.cli.runtime_wasm_pair_build import (
    _ensure_runtime_wasm_both,
    _prepare_runtime_wasm_pair,
)
from molt.cli.runtime_wasm_validation import _admit_runtime_wasm_validator
from molt.cli.rust_cpu_policy import RustCpuPolicy
from molt.artifact_publication import discard_staged_output
from molt.file_publication import staged_file_path
from molt.toolchain_identity import (
    StableRegularFileObservation,
    capture_stable_regular_file,
    verify_stable_regular_file_identity,
)
from molt.exact_json import loads_exact
from molt.cli.runtime_identity_schema import RUNTIME_ARTIFACT_METADATA_MAX_BYTES
from molt.file_locks import _shared_cache_lock
from molt.target_python import TargetPythonVersion
from molt import host_capacity, process_model


if TYPE_CHECKING:
    from molt.cli.cache_keys import FunctionDigests


@dataclass(frozen=True)
class _PreparedBackendDispatch:
    backend_env: dict[str, str]
    backend_bin: Path
    daemon_socket: Path | None
    daemon_ready: bool
    backend_daemon_config_digest: str | None
    backend_daemon_slot_digest: BackendDaemonSlotDigest | None


@dataclass(frozen=True)
class _BackendExecutionResult:
    backend_daemon_cached: bool | None
    backend_daemon_cache_tier: str | None
    backend_daemon_health: dict[str, Any] | None
    backend_emission_origin: BackendEmissionOrigin | None = None
    output_validation: BackendArtifactValidation | None = None


_MEMORY_AVAILABILITY_KEYS = (
    "MOLT_BACKEND_MEMORY_AVAILABLE_GB",
    "MOLT_CLI_MEMORY_AVAILABLE_GB",
    "MOLT_MEMORY_AVAILABLE_GB",
)


def _with_worker_memory_budget(env: Mapping[str, str]) -> dict[str, str]:
    """Give a native backend job this host's live memory and reserve.

    The backend admits each native batch worker only when its measured peak
    fits beside the running workers in this budget (molt-backend
    ``native_batch/worker/admission.rs``), so a cold build is bounded by
    memory, not by core count. A value a launcher or guard already set wins.
    Delegate the caller's remaining guarded tree slice independently of raw
    host availability. The backend charges its own live RSS to that slice.
    The figures are request resources, never cache-key inputs.
    """
    selected = dict(env)
    capacity = host_capacity.memory_capacity(selected)
    if capacity.tree_limit_bytes is not None:
        resident = process_model.current_process_resident_bytes()
        selected["MOLT_BACKEND_TREE_SLICE_BYTES"] = str(
            max(0, capacity.tree_limit_bytes - resident) if resident is not None else 0
        )
    if any(key in selected for key in _MEMORY_AVAILABILITY_KEYS):
        return selected
    available = capacity.available_bytes
    if available is None:
        return selected
    gib = 1024**3
    selected["MOLT_BACKEND_MEMORY_AVAILABLE_GB"] = f"{available / gib:.6f}"
    selected.setdefault(
        "MOLT_BACKEND_MEMORY_RESERVE_GB",
        f"{host_capacity.headroom_bytes(capacity) / gib:.6f}",
    )
    return selected


def _record_pipeline_stage_ms(
    stage_timings_ms: dict[str, float] | None,
    name: str,
    started_at: float,
) -> None:
    if stage_timings_ms is None:
        return
    stage_timings_ms[name] = round(
        max(0.0, (time.perf_counter() - started_at) * 1000.0),
        6,
    )


@dataclass(frozen=True)
class _BackendSelection:
    """The backend compiler one build lane dispatches.

    ``rust_cpu`` is the build's Rust CPU policy. It does not rename the binary,
    but it is part of the compiler identity that admission fingerprints.
    """

    cargo_profile: str
    features: tuple[str, ...]
    binary: Path
    rust_cpu: RustCpuPolicy


def _select_backend_binary(
    *,
    molt_root: Path,
    backend_cargo_profile: str,
    is_wasm: bool,
    codegen_backend: CodegenBackend,
    rust_cpu: RustCpuPolicy,
) -> _BackendSelection:
    """Select the backend compiler for a build lane.

    Build setup, backend dispatch, and the ``internal-backend-build`` prewarm
    all select here, so a prewarm admits the exact feature-tagged binary a
    later build runs. The feature authority folds the ``llvm`` codegen backend
    into both the Cargo features and the binary path.
    """
    backend_features = _backend_features_for_target(
        is_wasm=is_wasm,
        codegen_backend=codegen_backend,
    )
    return _BackendSelection(
        cargo_profile=backend_cargo_profile,
        features=backend_features,
        binary=_backend_bin_path(molt_root, backend_cargo_profile, backend_features),
        rust_cpu=rust_cpu,
    )


def _ensure_selected_backend_binary(
    selection: _BackendSelection,
    *,
    molt_root: Path,
    cargo_timeout: float | None,
    json_output: bool,
    stage_timings_ms: dict[str, float] | None = None,
    cargo_preparation: _CargoPreparation | None = None,
) -> _backend_binary._BackendBinaryEnsureResult:
    return _backend_binary._ensure_backend_binary(
        selection.binary,
        cargo_timeout=cargo_timeout,
        json_output=json_output,
        cargo_profile=selection.cargo_profile,
        project_root=molt_root,
        backend_features=selection.features,
        rust_cpu=selection.rust_cpu,
        stage_timings_ms=stage_timings_ms,
        cargo_preparation=cargo_preparation,
    )


def _prepare_backend_setup(
    *,
    is_wasm: bool,
    is_wasm_freestanding: bool = False,
    required_link_features: frozenset[str] = frozenset(),
    emit_mode: str,
    molt_root: Path,
    runtime_cargo_profile: str,
    target_triple: str | None,
    json_output: bool,
    cargo_timeout: float | None,
    target: Target,
    profile: BuildProfile,
    backend_cargo_profile: str,
    linked: bool,
    split_runtime: bool,
    project_root: Path,
    cache_dir: str | None,
    output_artifact: Path,
    warnings: list[str],
    cache: bool,
    ir: Mapping[str, Any],
    function_digests: FunctionDigests,
    reference_index: FunctionReferenceIndex | None = None,
    stdlib_body_digests: tuple[bytes, ...] | None = None,
    entry_module: str,
    module_graph_metadata: _ModuleGraphMetadata,
    target_python: TargetPythonVersion,
    stdlib_profile: str | None = DEFAULT_RUNTIME_STDLIB_PROFILE,
    native_artifact_plan: _ExternalPackageNativeArtifactPlan = (
        _EMPTY_EXTERNAL_PACKAGE_NATIVE_ARTIFACT_PLAN
    ),
    resolved_modules: set[str] | frozenset[str] | None = None,
    codegen: CodegenSelection,
    rust_cpu: RustCpuPolicy,
    stage_timings_ms: dict[str, float] | None = None,
    restore_application_artifact: bool = True,
    wasm_application_archive: bool = False,
) -> tuple[_PreparedBackendSetup | None, _CliFailure | None]:
    try:
        artifact_contract = resolve_backend_artifact_contract(
            target=target,
            emit_mode=emit_mode,
            wasm_application_archive=wasm_application_archive,
        )
    except ValueError as exc:
        return None, _fail(str(exc), json_output, command="build")
    if artifact_contract.native_target is not None:
        target_triple = artifact_contract.native_target.cargo_target
    extra_runtime_features: tuple[str, ...] = ()
    if native_artifact_plan.artifacts and not is_wasm:
        extra_runtime_features = SOURCE_EXTENSION_RUNTIME_FEATURES
    try:
        runtime_state = _initialize_runtime_artifact_state(
            is_wasm=is_wasm,
            emit_mode=emit_mode,
            molt_root=molt_root,
            runtime_cargo_profile=runtime_cargo_profile,
            target_triple=target_triple,
            stdlib_profile=stdlib_profile,
            extra_runtime_features=extra_runtime_features,
            rust_cpu=rust_cpu,
        )
    except InstalledRuntimeError as exc:
        return None, _fail(str(exc), json_output, command="build")
    if is_wasm:
        validator_error = _admit_runtime_wasm_validator(
            runtime_state, project_root=molt_root, json_output=json_output
        )
        if validator_error is not None:
            return None, validator_error
    backend_selection = _select_backend_binary(
        molt_root=molt_root,
        backend_cargo_profile=backend_cargo_profile,
        is_wasm=is_wasm,
        codegen_backend=codegen.backend,
        rust_cpu=rust_cpu,
    )
    backend_ensure_result: _backend_binary._BackendBinaryEnsureResult | None = None

    def ensure_backend(
        preparation: _CargoPreparation | None,
    ) -> _backend_binary._BackendBinaryEnsureResult:
        nonlocal backend_ensure_result
        started = time.perf_counter()
        result = _ensure_selected_backend_binary(
            backend_selection,
            molt_root=molt_root,
            cargo_timeout=cargo_timeout,
            json_output=json_output,
            stage_timings_ms=stage_timings_ms,
            cargo_preparation=preparation,
        )
        _record_pipeline_stage_ms(
            stage_timings_ms,
            "backend_setup_ensure_backend_binary"
            if preparation is None
            else "backend_setup_prerequisite_join",
            started,
        )
        backend_ensure_result = result
        return result

    def prepare_runtime(
        plan: RuntimeCargoPlan | None,
        materialize: Callable[[], bool],
        *,
        stage: Literal[
            "backend_setup_native_runtime_materialization",
            "backend_setup_runtime_wasm_materialization",
        ],
    ) -> bool:
        ready: bool | None = None

        def build_runtime() -> None:
            nonlocal ready
            started = time.perf_counter()
            ready = materialize()
            _record_pipeline_stage_ms(stage_timings_ms, stage, started)

        preparation = None if plan is None else _CargoPreparation(plan, build_runtime)
        if ensure_backend(preparation) and ready is None:
            build_runtime()
        return ready is True

    runtime_callable_symbols_digest = ""
    callable_symbols_start = time.perf_counter()
    runtime_callable_symbols_digest, callable_symbols_error = (
        _stage_runtime_callable_symbols_for_native_codegen(
            runtime_state,
            target_triple=target_triple,
            json_output=json_output,
            runtime_cargo_profile=runtime_cargo_profile,
            molt_root=molt_root,
            cargo_timeout=cargo_timeout,
            stdlib_profile=stdlib_profile,
            resolved_modules=resolved_modules,
            stage_timings_ms=stage_timings_ms,
            prepare_runtime_build=partial(
                prepare_runtime, stage="backend_setup_native_runtime_materialization"
            ),
        )
    )
    _record_pipeline_stage_ms(
        stage_timings_ms,
        "backend_setup_runtime_callable_symbols"
        if backend_ensure_result is None
        else "backend_setup_native_codegen_join",
        callable_symbols_start,
    )
    if backend_ensure_result is not None and not backend_ensure_result:
        return None, _fail(backend_ensure_result.message, json_output, command="build")
    if callable_symbols_error is not None:
        return None, callable_symbols_error

    def runtime_wasm_failure() -> _CliFailure:
        failure = runtime_state.runtime_wasm_build_failure
        return _fail(
            "Runtime wasm build failed" if failure is None else failure.summary,
            json_output,
            command="build",
            data=None
            if failure is None
            else {"runtime_wasm_failure": failure.json_payload()},
        )

    runtime_wasm_codegen_digest = ""
    runtime_ready = False
    if is_wasm and codegen.backend == "llvm" and not (split_runtime or linked):
        # An LLVM wasm32 object is published linked, or as a side module beside
        # its runtime (`--split-runtime`); an unlinked object runs nowhere.
        return None, _fail(
            "--target wasm --backend llvm publishes a linked module or a split "
            "runtime (pass --linked or --split-runtime)",
            json_output,
            command="build",
        )
    if is_wasm:
        # Resolve runtime inputs before invoking either producer. Materialize
        # and bind this plan before admitting any app cache tier below.
        runtime_plan_start = time.perf_counter()
        materialize_runtime_wasm = _prepare_runtime_wasm_pair(
            runtime_state,
            json_output=json_output,
            build_profile=profile,
            cargo_profile=runtime_cargo_profile,
            cargo_timeout=cargo_timeout,
            project_root=molt_root,
            simd_enabled=runtime_wasm_simd_policy(),
            freestanding=is_wasm_freestanding,
            stdlib_profile=stdlib_profile,
            resolved_modules=resolved_modules,
            required_link_features=required_link_features,
            required_exports=native_artifact_plan.runtime_export_symbols() or None,
            bind_for_codegen=True,
            codegen_use=RuntimeWasmCodegenUse.for_output(
                linked=linked, split_runtime=split_runtime
            ),
            verify_before_materialization=True,
        )
        _record_pipeline_stage_ms(
            stage_timings_ms, "backend_setup_runtime_wasm_plan", runtime_plan_start
        )
        if materialize_runtime_wasm is None:
            return None, runtime_wasm_failure()
        runtime_ready = prepare_runtime(
            materialize_runtime_wasm.cargo_plan,
            materialize_runtime_wasm,
            stage="backend_setup_runtime_wasm_materialization",
        )
    if backend_ensure_result is None:
        backend_ensure_result = ensure_backend(None)
    if not backend_ensure_result:
        return None, _fail(backend_ensure_result.message, json_output, command="build")
    # The admitted generation, resolved once: every later step of this build
    # runs these bytes, whatever another build publishes meanwhile.
    backend_bin = backend_ensure_result.binary
    assert backend_bin is not None
    if is_wasm:
        if not runtime_ready:
            return None, runtime_wasm_failure()
        binding = runtime_state.runtime_wasm_codegen_binding
        if binding is None:
            return None, _fail(
                "Runtime WASM code generation lacks a bound pair",
                json_output,
                command="build",
            )
        runtime_wasm_codegen_digest = binding.semantic_digest
        runtime_state.wasm_runtime_callable_binding = None
        if codegen.backend == "llvm":
            try:
                reloc = binding.generation.reloc_member_identity
                runtime_state.wasm_runtime_callable_binding = (
                    wasm_runtime_callable_binding(
                        reloc,
                        binding.generation.observe_linking_names,
                        projection_path=reloc.path,
                    )
                )
            except (OSError, ValueError) as exc:
                return None, _fail(str(exc), json_output, command="build")
    cache_setup_start = time.perf_counter()
    try:
        cache_setup = _backend_cache_setup._prepare_backend_cache_setup(
            backend_bin=backend_bin,
            cache_enabled=cache,
            ir=ir,
            function_digests=function_digests,
            reference_index=reference_index,
            stdlib_body_digests=stdlib_body_digests,
            target=target,
            artifact_contract=artifact_contract,
            profile=profile,
            runtime_cargo_profile=runtime_cargo_profile,
            backend_cargo_profile=backend_cargo_profile,
            emit_mode=emit_mode,
            is_wasm=is_wasm,
            linked=linked,
            project_root=project_root,
            cache_dir=cache_dir,
            output_artifact=output_artifact,
            warnings=warnings,
            entry_module=entry_module,
            module_graph_metadata=module_graph_metadata,
            target_python=target_python,
            stdlib_profile=stdlib_profile,
            native_artifact_plan=native_artifact_plan,
            native_runtime_codegen_binding=runtime_state.runtime_callable_binding,
            runtime_wasm_codegen_digest=runtime_wasm_codegen_digest,
            backend_compiler_fingerprint=backend_ensure_result.cache_compiler_fingerprint,
            backend_binary_observation=backend_ensure_result.binary_observation,
            codegen=codegen,
            rust_cpu=rust_cpu,
            stage_timings_ms=stage_timings_ms,
            restore_application_artifact=restore_application_artifact,
        )
    except (NativeSymbolInspectionError, OSError, ValueError) as error:
        return None, _fail(str(error), json_output, command="build")
    _record_pipeline_stage_ms(
        stage_timings_ms,
        "backend_setup_prepare_cache",
        cache_setup_start,
    )
    if emit_mode != "obj" and not runtime_callable_symbols_digest:
        _maybe_start_native_runtime_lib_ready_async(
            runtime_state,
            target_triple=target_triple,
            json_output=json_output,
            runtime_cargo_profile=runtime_cargo_profile,
            molt_root=molt_root,
            cargo_timeout=cargo_timeout,
            diagnostics_enabled=False,
            phase_starts=None,
            stdlib_profile=stdlib_profile,
            resolved_modules=resolved_modules,
        )
    return _PreparedBackendSetup(
        backend="llvm" if "llvm" in backend_selection.features else target_name(target),
        runtime_state=runtime_state,
        backend_bin=backend_bin,
        cache_setup=cache_setup,
        cache_hit=cache_setup.cache_hit,
        cache_hit_tier=cache_setup.cache_hit_tier,
        cache_key=cache_setup.cache_key,
        function_cache_key=cache_setup.function_cache_key,
        cache_path=cache_setup.cache_path,
        function_cache_path=cache_setup.function_cache_path,
        stdlib_object_path=cache_setup.stdlib_object_path,
        cache_candidates=list(cache_setup.cache_candidates),
        runtime_callable_symbols_digest=runtime_callable_symbols_digest,
        backend_compiler_fingerprint=backend_ensure_result.cache_compiler_fingerprint,
    ), None


def _prepare_backend_runtime_context(
    *,
    prepared_backend_setup: _PreparedBackendSetup,
    profile: BuildProfile,
    is_wasm_freestanding: bool,
    json_output: bool,
    runtime_cargo_profile: str,
    cargo_timeout: float | None,
    molt_root: Path,
    stdlib_profile: str | None = DEFAULT_RUNTIME_STDLIB_PROFILE,
    resolved_modules: set[str] | frozenset[str] | None = None,
    required_link_features: frozenset[str] = frozenset(),
    target_triple: str | None = None,
    native_artifact_plan: _ExternalPackageNativeArtifactPlan = (
        _EMPTY_EXTERNAL_PACKAGE_NATIVE_ARTIFACT_PLAN
    ),
) -> tuple[_PreparedBackendRuntimeContext | None, _CliFailure | None]:
    runtime_state = prepared_backend_setup.runtime_state
    native_runtime_exports = native_artifact_plan.runtime_export_symbols()

    def runtime_export_requirements(
        required_exports: set[str] | frozenset[str] | None,
    ) -> set[str] | frozenset[str] | None:
        if not native_runtime_exports:
            return required_exports
        if required_exports is None:
            return native_runtime_exports
        return frozenset(required_exports) | native_runtime_exports

    def ensure_runtime_wasm_both(
        required_exports: set[str] | frozenset[str] | None = None,
    ) -> bool:
        if (
            required_exports is None
            and runtime_state.runtime_wasm_codegen_binding is not None
        ):
            # Setup already admitted the pair before cache lookup. Dispatch
            # consumes it; final emitted imports still take fresh admission below.
            return True
        # The pair authority selects the exact staticlib+cdylib producer once,
        # validates both nested finalizers with per-member Cargo building
        # disabled, and commits one immutable generation. It fails closed rather
        # than falling back to per-member compilation or publication.
        bind_for_codegen = required_exports is None
        required_exports = runtime_export_requirements(required_exports)
        return _ensure_runtime_wasm_both(
            runtime_state,
            json_output=json_output,
            build_profile=profile,
            cargo_profile=runtime_cargo_profile,
            cargo_timeout=cargo_timeout,
            project_root=molt_root,
            simd_enabled=runtime_wasm_simd_policy(),
            freestanding=is_wasm_freestanding,
            stdlib_profile=stdlib_profile,
            resolved_modules=resolved_modules,
            required_link_features=required_link_features,
            required_exports=required_exports,
            bind_for_codegen=bind_for_codegen,
        )

    if not prepared_backend_setup.runtime_callable_symbols_digest:
        _, callable_symbols_error = _stage_runtime_callable_symbols_for_native_codegen(
            runtime_state,
            target_triple=target_triple,
            json_output=json_output,
            runtime_cargo_profile=runtime_cargo_profile,
            molt_root=molt_root,
            cargo_timeout=cargo_timeout,
            stdlib_profile=stdlib_profile,
            resolved_modules=resolved_modules,
            is_wasm_freestanding=is_wasm_freestanding,
        )
        if callable_symbols_error is not None:
            return None, callable_symbols_error

    return _PreparedBackendRuntimeContext(
        runtime_state=runtime_state,
        backend_bin=prepared_backend_setup.backend_bin,
        runtime_lib=runtime_state.runtime_lib,
        ensure_runtime_wasm_both=ensure_runtime_wasm_both,
        cache_setup=prepared_backend_setup.cache_setup,
        cache_hit=prepared_backend_setup.cache_hit,
        cache_hit_tier=prepared_backend_setup.cache_hit_tier,
        cache_key=prepared_backend_setup.cache_key,
        function_cache_key=prepared_backend_setup.function_cache_key,
        cache_path=prepared_backend_setup.cache_path,
        function_cache_path=prepared_backend_setup.function_cache_path,
        stdlib_object_path=prepared_backend_setup.stdlib_object_path,
        backend_compiler_fingerprint=prepared_backend_setup.backend_compiler_fingerprint,
    ), None


def _start_backend_daemon_under_lock(
    backend_bin: Path,
    daemon_socket: Path,
    *,
    cargo_profile: str,
    project_root: Path,
    config_digest: str | None,
    slot_digest: BackendDaemonSlotDigest | None,
    startup_timeout: float | None,
    json_output: bool,
    warnings: list[str],
    backend_env: Mapping[str, str] | None,
    phase: str,
) -> tuple[bool, _CliFailure | None]:
    """One startup/restart acquisition boundary; inner failures retain identity."""
    started = time.perf_counter()
    try:
        with _build_lock(
            project_root,
            f"backend-daemon.{cargo_profile}",
        ):
            ready = _start_backend_daemon(
                backend_bin,
                daemon_socket,
                cargo_profile=cargo_profile,
                project_root=project_root,
                config_digest=config_digest,
                slot_digest=slot_digest,
                startup_timeout=startup_timeout,
                json_output=json_output,
                warnings=warnings,
                backend_env=backend_env,
            )
        return ready, None
    except BuildLockAcquisitionError as exc:
        return False, _fail(
            f"Backend daemon lock acquisition failed: {exc}",
            json_output,
            command="build",
            data={
                "failure": {"phase": phase},
                "stage_timings_ms": {
                    phase: (time.perf_counter() - started) * 1000.0,
                },
            },
        )


def _prepare_backend_dispatch(
    *,
    is_wasm: bool,
    backend_environment: Mapping[str, str],
    deterministic: bool,
    profile: BuildProfile,
    cargo_timeout: float | None,
    molt_root: Path,
    target_triple: str | None,
    backend_cargo_profile: str,
    diagnostics_enabled: bool,
    phase_starts: dict[str, float],
    json_output: bool,
    backend_daemon_config_digest: str | None,
    warnings: list[str],
    codegen: CodegenSelection,
    rust_cpu: RustCpuPolicy,
    backend_bin: Path | None = None,
    backend_binary_observation: StableRegularFileObservation | None = None,
    backend_compiler_fingerprint: str | None = None,
    start_daemon: bool = True,
    capture_origin: bool = False,
    native_runtime_codegen_binding: RuntimeCallableBinding | None = None,
) -> tuple[_PreparedBackendDispatch | None, _CliFailure | None]:
    backend_environment = dict(backend_environment)
    backend_environment.pop("MOLT_EMISSION_SCOPE", None)
    try:
        if capture_origin:
            scope = validate_emission_scope(os.environ.get("MOLT_EMISSION_SCOPE"))
            if scope is not None:
                backend_environment["MOLT_EMISSION_SCOPE"] = scope
        if not is_wasm and native_runtime_codegen_binding is None:
            raise ValueError(
                "native backend dispatch requires an admitted runtime binding"
            )
        backend_env = _backend_environment_with_compiler_fingerprint(
            native_runtime_codegen_environment(
                backend_environment, native_runtime_codegen_binding
            ),
            backend_compiler_fingerprint,
        )
    except (OSError, ValueError) as exc:
        return None, _fail(str(exc), json_output, command="build")
    # Single source of truth (shared with setup, the backend prewarm, and the
    # cache-key binary-identity resolver): the 'llvm' feature is folded in by
    # the helper for the llvm codegen backend so the backend binary is compiled
    # with inkwell/LLVM support and the feature-tagged path/identity stays
    # consistent.
    backend_features: tuple[str, ...] = _backend_features_for_target(
        is_wasm=is_wasm,
        codegen_backend=codegen.backend,
    )
    if deterministic or profile == "release":
        backend_env.setdefault("SOURCE_DATE_EPOCH", "315532800")

    if backend_bin is None:
        backend_selection = _select_backend_binary(
            molt_root=molt_root,
            backend_cargo_profile=backend_cargo_profile,
            is_wasm=is_wasm,
            codegen_backend=codegen.backend,
            rust_cpu=rust_cpu,
        )
        backend_ensure_result = _ensure_selected_backend_binary(
            backend_selection,
            molt_root=molt_root,
            cargo_timeout=cargo_timeout,
            json_output=json_output,
        )
        if not backend_ensure_result:
            return None, _fail(
                backend_ensure_result.message, json_output, command="build"
            )
        backend_bin = backend_ensure_result.binary
        backend_binary_observation = backend_ensure_result.binary_observation
        assert backend_bin is not None
        backend_env = _backend_environment_with_compiler_fingerprint(
            backend_env, backend_ensure_result.cache_compiler_fingerprint
        )

    try:
        # Cache resolution only selects this path. Every actual dispatch,
        # including fact graphs and daemon requests, binds its writer custody.
        prepare_backend_debug_artifact_dir(backend_env)
    except (OSError, RuntimeError, ValueError) as exc:
        return None, _fail(str(exc), json_output, command="build")

    return _prepare_compiler_process(
        molt_root=molt_root,
        backend_cargo_profile=backend_cargo_profile,
        backend_env=backend_env,
        backend_bin=backend_bin,
        backend_binary_observation=backend_binary_observation,
        target_triple=target_triple,
        backend_features=backend_features,
        start_daemon=start_daemon,
        backend_daemon_config_digest=backend_daemon_config_digest,
        phase_starts=phase_starts if diagnostics_enabled else None,
        json_output=json_output,
        warnings=warnings,
    )


def _prepare_compiler_process(
    *,
    molt_root: Path,
    backend_cargo_profile: str,
    backend_env: dict[str, str],
    backend_bin: Path,
    backend_binary_observation: StableRegularFileObservation | None,
    target_triple: str | None,
    backend_features: tuple[str, ...],
    start_daemon: bool,
    backend_daemon_config_digest: str | None,
    phase_starts: dict[str, float] | None,
    json_output: bool,
    warnings: list[str],
) -> tuple[_PreparedBackendDispatch | None, _CliFailure | None]:
    """Acquire the same compiler process for source and code generation."""
    daemon_socket: Path | None = None
    daemon_ready = False
    daemon_config_digest = backend_daemon_config_digest
    daemon_slot_digest: BackendDaemonSlotDigest | None = None
    if start_daemon and _backend_daemon_enabled():
        try:
            daemon_config_digest = _backend_daemon_config_digest(
                molt_root,
                backend_cargo_profile,
                env=backend_env,
                backend_bin=backend_bin,
                backend_binary_observation=backend_binary_observation,
                target_triple=target_triple,
                backend_features=backend_features,
            )
            daemon_slot_digest = _backend_daemon_slot_digest(
                molt_root,
                backend_cargo_profile,
                env=backend_env,
                target_triple=target_triple,
                backend_features=backend_features,
            )
        except CompilerIdentityError as exc:
            return None, _fail(str(exc), json_output, command="build")
        if phase_starts is not None and "backend_daemon_setup" not in phase_starts:
            phase_starts["backend_daemon_setup"] = time.perf_counter()
        daemon_socket = _backend_daemon_socket_path(
            molt_root,
            backend_cargo_profile,
            config_digest=daemon_config_digest,
        )
        startup_timeout = _backend_daemon_start_timeout()
        daemon_ready, daemon_lock_failure = _start_backend_daemon_under_lock(
            backend_bin,
            daemon_socket,
            cargo_profile=backend_cargo_profile,
            project_root=molt_root,
            config_digest=daemon_config_digest,
            slot_digest=daemon_slot_digest,
            startup_timeout=startup_timeout,
            json_output=json_output,
            warnings=warnings,
            backend_env=backend_env,
            phase="backend_daemon_start_lock",
        )
        if daemon_lock_failure is not None:
            return None, daemon_lock_failure

    return _PreparedBackendDispatch(
        backend_env=backend_env,
        backend_bin=backend_bin,
        daemon_socket=daemon_socket,
        daemon_ready=daemon_ready,
        backend_daemon_config_digest=daemon_config_digest,
        backend_daemon_slot_digest=daemon_slot_digest,
    ), None


def _execute_backend_compile(
    *,
    capture_origin: bool = False,
    cache: bool,
    cache_path: Path | None,
    function_cache_path: Path | None,
    artifacts_root: Path,
    is_wasm: bool,
    diagnostics_enabled: bool,
    phase_starts: dict[str, float],
    daemon_ready: bool,
    daemon_socket: Path | None,
    project_root: Path,
    output_artifact: Path,
    cache_key: str | None,
    function_cache_key: str | None,
    cache_setup: _BackendCacheSetup,
    backend_daemon_config_digest: str | None,
    backend_daemon_slot_digest: BackendDaemonSlotDigest | None,
    entry_module: str,
    program: BackendIrProgram,
    json_output: bool,
    warnings: list[str],
    verbose: bool,
    backend_bin: Path,
    backend_env: Mapping[str, str],
    backend_timeout: float | None,
    molt_root: Path,
    backend_cargo_profile: str,
    _ensure_backend_ir_lease: Callable[[], BackendIrLease],
    held_program: HeldBackendProgram | Callable[[], HeldBackendProgram] | None = None,
    cache_hit: bool,
    backend_daemon_cached: bool | None,
    backend_daemon_cache_tier: str | None,
    backend_daemon_health: dict[str, Any] | None,
    codegen: CodegenSelection,
    native_runtime_codegen_binding: RuntimeCallableBinding | None = None,
) -> tuple[_BackendExecutionResult | None, _CliFailure | None]:
    backend_emission_origin: BackendEmissionOrigin | None = None
    output_validation: BackendArtifactValidation | None = None
    target_triple = cache_setup.artifact_contract.target_triple
    # Both daemon and one-shot dispatch consume the same effective operation.
    backend_env = _backend_request_environment(
        backend_env,
        entry_module=entry_module
        if cache_setup.artifact_contract.native_job_kind is not None
        else None,
        stdlib_object_path=cache_setup.stdlib_object_path,
        stdlib_object_cache_key=cache_setup.stdlib_object_cache_key,
        stdlib_object_manifest=cache_setup.stdlib_object_manifest,
        stdlib_modules_json=cache_setup.stdlib_modules_json,
    )
    if cache_setup.artifact_contract.native_job_kind is not None:
        backend_env = _with_worker_memory_budget(backend_env)
    try:
        if (
            cache_setup.artifact_contract.native_job_kind is not None
            and native_runtime_codegen_binding is None
        ):
            raise ValueError(
                "native backend execution requires an admitted runtime binding"
            )
        backend_env = native_runtime_codegen_environment(
            backend_env, native_runtime_codegen_binding
        )
    except (OSError, ValueError) as exc:
        return None, _fail(str(exc), json_output, command="build")
    backend_output_ctx: ContextManager[Path]
    # One-shot backend subprocess compilation should always write to a fresh
    # artifact path and stage atomically into cache/output afterward. Writing
    # directly into the cache artifact path couples codegen to cache lifecycle
    # and breaks first-build correctness when a toolchain rebuild invalidates
    # cache directories in the same command.
    backend_output_ctx = _temporary_backend_output_path(
        artifacts_root,
        artifact_contract=cache_setup.artifact_contract,
    )
    native_output_kind = (
        cache_setup.artifact_contract.native_job_kind or NativeArtifactKind.OBJECT
    )
    with backend_output_ctx as backend_output, ExitStack() as origin_custody:
        daemon_identity_path = (
            _backend_daemon_identity_path(
                molt_root,
                backend_cargo_profile,
                config_digest=backend_daemon_config_digest,
            )
            if daemon_socket is not None
            else None
        )
        daemon_identity = (
            _read_backend_daemon_identity(daemon_identity_path)
            if daemon_identity_path is not None
            else None
        )
        backend_compiled = False
        backend_output_written = True
        backend_output_exists = False
        daemon_error: str | None = None
        output_sync_state_path: Path | None = None
        output_sync_state: dict[str, Any] | None = None
        output_artifact_stat: os.stat_result | None = None
        skip_module_output_if_synced = False
        skip_function_output_if_synced = False
        synced_output = None
        if held_program is not None:
            if diagnostics_enabled:
                phase_starts["backend_held_compile"] = time.perf_counter()
            if (archive := cache_setup.stdlib_object_path) is not None:
                archive.parent.mkdir(parents=True, exist_ok=True)
            backend_output.parent.mkdir(parents=True, exist_ok=True)
            backend_env.setdefault("RAYON_NUM_THREADS", str(host_capacity.cpu_count()))
            try:
                linked = (
                    held_program
                    if isinstance(held_program, HeldBackendProgram)
                    else held_program()
                )
            except (OSError, ValueError, SyntaxFactsError) as exc:
                return None, _fail(
                    f"Backend link preparation failed: {exc}",
                    json_output,
                    command="build",
                )
            request, error = _backend_daemon_compile_request_bytes(
                ir_path=None,
                prepared_generation=linked.generation,
                backend_output=backend_output,
                artifact_contract=cache_setup.artifact_contract,
                cache_key=cache_key,
                function_cache_key=function_cache_key,
                config_digest=backend_daemon_config_digest,
                skip_module_output_if_synced=False,
                skip_function_output_if_synced=False,
                entry_module=entry_module,
                stdlib_object_path=cache_setup.stdlib_object_path,
                stdlib_object_cache_key=cache_setup.stdlib_object_cache_key,
                stdlib_object_manifest=cache_setup.stdlib_object_manifest,
                stdlib_modules_json=cache_setup.stdlib_modules_json,
                native_runtime_codegen_binding=native_runtime_codegen_binding,
                request_environment=backend_env,
            )
            try:
                if request is None:
                    raise SyntaxFactsError(
                        error or "no request for the prepared compiler"
                    )
                backend_emission_origin = linked.compile(request, backend_output)
            except (OSError, ValueError, SyntaxFactsError) as exc:
                return None, _fail(
                    f"Prepared backend compile failed: {exc}",
                    json_output,
                    command="build",
                )
            backend_compiled = True
        elif daemon_ready and daemon_socket is not None:
            output_sync_state_path = _artifact_sync_state_path(
                project_root, output_artifact
            )
            output_sync_state = _read_artifact_sync_state(output_sync_state_path)
            try:
                output_artifact_stat = output_artifact.stat()
            except OSError:
                output_artifact_stat = None
            synced_output = _backend_daemon_output_sync(
                project_root,
                output_artifact,
                artifact_contract=cache_setup.artifact_contract,
                cache_key=cache_key if cache else None,
                function_cache_key=(
                    function_cache_key
                    if cache and function_cache_key != cache_key
                    else None
                ),
                stdlib_object_path=cache_setup.stdlib_object_path,
                stdlib_object_cache_key=cache_setup.stdlib_object_cache_key,
                stdlib_object_manifest=cache_setup.stdlib_object_manifest,
                stdlib_modules=cache_setup.stdlib_modules,
                state_path=output_sync_state_path,
                state=output_sync_state,
                output_stat=output_artifact_stat,
            )
            if synced_output is not None:
                skip_module_output_if_synced = synced_output.tier == "module"
                skip_function_output_if_synced = synced_output.tier == "function"

            if diagnostics_enabled and "backend_daemon_compile" not in phase_starts:
                phase_starts["backend_daemon_compile"] = time.perf_counter()
            # Keep probe/full request selection centralized in
            # _compile_with_backend_daemon(). Eagerly encoding the full
            # request here defeats the daemon's probe-only warm-cache path.
            daemon_log_path: Path | None = None
            daemon_log_offset: int | None = None
            # Stream the daemon log delta back to the user when they have
            # explicitly asked for backend diagnostics (--verbose, or any of
            # the diagnostic env knobs like TIR_OPT_STATS=1). Without the
            # env-knob branch the user can set the knob, run a build, and
            # see no output — the daemon writes diagnostics to its log
            # file rather than to the parent's stderr, so the request-scoped
            # delta is the only path that surfaces them.
            forward_daemon_log = verbose or backend_output_requested()
            if forward_daemon_log and not json_output:
                daemon_log_path = _backend_daemon_log_path(
                    molt_root,
                    backend_cargo_profile,
                    config_digest=backend_daemon_config_digest,
                )
                daemon_log_offset = _backend_daemon_log_mark(daemon_log_path)
            daemon_compile = _compile_with_backend_daemon(
                daemon_socket,
                native_runtime_codegen_binding=native_runtime_codegen_binding,
                project_root=molt_root,
                program=program,
                backend_output=backend_output,
                synced_output=output_artifact,
                artifact_contract=cache_setup.artifact_contract,
                cache_key=cache_key,
                function_cache_key=function_cache_key,
                config_digest=backend_daemon_config_digest,
                skip_module_output_if_synced=skip_module_output_if_synced,
                skip_function_output_if_synced=skip_function_output_if_synced,
                entry_module=entry_module,
                stdlib_object_path=cache_setup.stdlib_object_path,
                stdlib_object_cache_key=cache_setup.stdlib_object_cache_key,
                stdlib_object_manifest=cache_setup.stdlib_object_manifest,
                stdlib_modules_json=cache_setup.stdlib_modules_json,
                timeout=None,
                daemon_identity=daemon_identity,
                request_environment=backend_env,
            )
            backend_compiled = daemon_compile.ok
            backend_output_written = daemon_compile.output_written
            daemon_error = daemon_compile.error
            backend_output_exists = daemon_compile.output_exists
            # Show output in this request's observed daemon-log interval.
            # Concurrent requests can contribute to the same interval. A
            # rolling tail would also replay output from previous builds.
            if daemon_log_path is not None and daemon_log_offset is not None:
                daemon_log_delta = _backend_daemon_log_since(
                    daemon_log_path, daemon_log_offset
                )
                if daemon_log_delta:
                    print(daemon_log_delta, file=sys.stderr)
            if daemon_compile.cached is not None:
                backend_emission_origin = daemon_compile.origin
                backend_daemon_cached = daemon_compile.cached
            if daemon_compile.cache_tier is not None:
                backend_daemon_cache_tier = daemon_compile.cache_tier
            daemon_health = daemon_compile.health
            if daemon_health is not None:
                backend_daemon_health = daemon_health
            if (
                not backend_compiled
                and not daemon_compile.full_request_sent
                and _backend_daemon_retryable_error(daemon_error)
            ):
                if diagnostics_enabled and "backend_daemon_restart" not in phase_starts:
                    phase_starts["backend_daemon_restart"] = time.perf_counter()
                restart_timeout = _backend_daemon_start_timeout()
                daemon_ready, daemon_lock_failure = _start_backend_daemon_under_lock(
                    backend_bin,
                    daemon_socket,
                    cargo_profile=backend_cargo_profile,
                    project_root=molt_root,
                    config_digest=backend_daemon_config_digest,
                    slot_digest=backend_daemon_slot_digest,
                    startup_timeout=restart_timeout,
                    json_output=json_output,
                    warnings=warnings,
                    backend_env=backend_env,
                    phase="backend_daemon_restart_lock",
                )
                if daemon_lock_failure is not None:
                    return None, daemon_lock_failure

                if daemon_ready:
                    daemon_compile = _compile_with_backend_daemon(
                        daemon_socket,
                        native_runtime_codegen_binding=native_runtime_codegen_binding,
                        project_root=molt_root,
                        program=program,
                        backend_output=backend_output,
                        synced_output=output_artifact,
                        artifact_contract=cache_setup.artifact_contract,
                        cache_key=cache_key,
                        function_cache_key=function_cache_key,
                        config_digest=backend_daemon_config_digest,
                        skip_module_output_if_synced=skip_module_output_if_synced,
                        skip_function_output_if_synced=skip_function_output_if_synced,
                        entry_module=entry_module,
                        stdlib_object_path=cache_setup.stdlib_object_path,
                        stdlib_object_cache_key=cache_setup.stdlib_object_cache_key,
                        stdlib_object_manifest=cache_setup.stdlib_object_manifest,
                        stdlib_modules_json=cache_setup.stdlib_modules_json,
                        timeout=None,
                        request_environment=backend_env,
                        daemon_identity=(
                            _read_backend_daemon_identity(daemon_identity_path)
                            if daemon_identity_path is not None
                            else None
                        ),
                    )
                    backend_compiled = daemon_compile.ok
                    backend_output_written = daemon_compile.output_written
                    daemon_error = daemon_compile.error
                    backend_output_exists = daemon_compile.output_exists
                    if daemon_compile.cached is not None:
                        backend_emission_origin = daemon_compile.origin
                        backend_daemon_cached = daemon_compile.cached
                    if daemon_compile.cache_tier is not None:
                        backend_daemon_cache_tier = daemon_compile.cache_tier
                    daemon_health = daemon_compile.health
                    if daemon_health is not None:
                        backend_daemon_health = daemon_health
            warnings.extend(
                f"backend daemon: {warning}" for warning in daemon_compile.warnings
            )
            if not backend_compiled:
                # Every refused daemon result names its reason.
                assert daemon_error is not None, daemon_compile
                return None, _fail(
                    f"Backend daemon compile failed: {daemon_error}",
                    json_output,
                    command="build",
                )
        if not backend_output_written:
            if synced_output is None:
                return None, _fail(
                    "Backend daemon skipped output write without a synced-artifact contract",
                    json_output,
                    command="build",
                )
            try:
                verify_stable_regular_file_identity(
                    synced_output.identity, label="synchronized backend output"
                )
            except (OSError, ValueError) as exc:
                return None, _fail(str(exc), json_output, command="build")
            output_validation = BackendArtifactValidation(
                cache_setup.artifact_contract, synced_output.identity
            )
        if not backend_compiled:
            if diagnostics_enabled and "backend_subprocess_compile" not in phase_starts:
                phase_starts["backend_subprocess_compile"] = time.perf_counter()
            if cache_setup.artifact_contract.native_job_kind is not None:
                if cache_setup.stdlib_object_path is not None:
                    cache_setup.stdlib_object_path.parent.mkdir(
                        parents=True, exist_ok=True
                    )
                # The subprocess backend runs after the frontend, as the daemon
                # does, and worker admission already bounds its workers by
                # memory: it takes every CPU the daemon would (HF-977).
                backend_env.setdefault(
                    "RAYON_NUM_THREADS", str(host_capacity.cpu_count())
                )
            cmd = _factgraph.backend_command_prefix(
                backend_bin=backend_bin,
                native_output_kind=native_output_kind,
                target_triple=target_triple,
            )
            cmd_with_output = cmd + ["--output", str(backend_output)]
            origin_path: Path | None = None
            if capture_origin:
                origin_path = staged_file_path(
                    backend_output, purpose="emission-origin", suffix=".json"
                )
                origin_custody.callback(discard_staged_output, origin_path)
                cmd_with_output.extend(["--capture-origin", str(origin_path)])
                if scope := backend_env.get("MOLT_EMISSION_SCOPE"):
                    cmd_with_output.extend(["--emission-scope", scope])
            # Ensure the output directory exists — --rebuild may have
            # cleared the cache tree, and the backend's own
            # ensure_output_parent_dir may race with ld -r timing.
            backend_output.parent.mkdir(parents=True, exist_ok=True)
            _entry_name = entry_module or "program"
            try:
                ir_lease = _ensure_backend_ir_lease()
            except (OSError, TypeError, ValueError, OverflowError) as exc:
                return None, _fail(
                    f"Backend IR lease write failed: {exc}",
                    json_output,
                    command="build",
                )
            cmd_with_output.extend(
                [
                    "--ir-format",
                    BACKEND_IR_LEASE_FORMAT,
                    "--ir-file",
                    str(ir_lease.path),
                ]
            )
            try:
                backend_process = _run_subprocess_captured_to_tempfiles(
                    cmd_with_output,
                    env=backend_env,
                    timeout=backend_timeout,
                    progress_label=None
                    if json_output
                    else (
                        f"Compiling {_entry_name} ({target_triple or 'native'}, {backend_cargo_profile} compiler)"
                    ),
                )
            except subprocess.TimeoutExpired:
                return None, _fail(
                    "Backend compilation timed out",
                    json_output,
                    command="build",
                )
            except OSError as exc:
                return None, _fail(
                    f"Backend compilation could not start: {exc}",
                    json_output,
                    command="build",
                )
            # Emit each captured stream once. Failed commands and requested
            # backend diagnostics (as on the daemon path) expose both streams
            # even without verbosity; JSON diagnostics stay structured.
            backend_stderr = _subprocess_output_text(backend_process.stderr)
            backend_stdout = _subprocess_output_text(backend_process.stdout)
            if not json_output and (
                verbose or backend_output_requested() or backend_process.returncode != 0
            ):
                if backend_stderr:
                    print(backend_stderr, end="", file=sys.stderr)
                if backend_stdout:
                    print(backend_stdout, end="")
            if backend_process.returncode != 0:
                # Build a more informative error message
                _fail_detail_parts = ["Backend compilation failed"]
                _fail_detail_parts.append(f" (exit code {backend_process.returncode})")
                if not backend_stderr and not backend_stdout:
                    _fail_detail_parts.append(
                        ".\nNo output from the backend. "
                        "Run with --verbose for more details."
                    )
                elif json_output:
                    # For JSON output, include stderr in the message since
                    # we didn't print it above.
                    _stderr_tail = (backend_stderr or "").strip()
                    if _stderr_tail:
                        # Include the last few lines of stderr for context
                        _stderr_lines = _stderr_tail.splitlines()
                        if len(_stderr_lines) > 10:
                            _stderr_tail = "\n".join(
                                ["...(truncated)"] + _stderr_lines[-10:]
                            )
                        _fail_detail_parts.append(f":\n{_stderr_tail}")
                else:
                    _fail_detail_parts.append(".")
                return None, _fail(
                    "".join(_fail_detail_parts),
                    json_output,
                    backend_process.returncode or 1,
                    command="build",
                )
            if origin_path is not None:
                try:
                    _, payload = capture_stable_regular_file(
                        origin_path,
                        label="backend emission origin",
                        max_bytes=RUNTIME_ARTIFACT_METADATA_MAX_BYTES,
                    )
                    backend_emission_origin = BackendEmissionOrigin.from_payload(
                        loads_exact(payload.decode("utf-8"))
                    )
                    if (
                        backend_emission_origin.producer.kind != "one-shot"
                        or backend_emission_origin.producer.scope
                        != backend_env.get("MOLT_EMISSION_SCOPE")
                    ):
                        raise ValueError(
                            "one-shot emission names another producer scope"
                        )
                    backend_emission_origin.verify_output(backend_output)
                    if backend_emission_origin.input != ir_lease.expected_input:
                        raise ValueError(
                            "one-shot emission names a different consumed input assembly"
                        )
                except (OSError, ValueError) as exc:
                    return None, _fail(
                        f"Backend emission capture failed: {exc}",
                        json_output,
                        command="build",
                    )
            backend_output_written = True
        if backend_output_written and not (
            daemon_ready and backend_compiled and backend_output_exists
        ):
            if not backend_output.exists():
                return None, _fail(
                    "Backend output missing", json_output, command="build"
                )
        if backend_output_written:
            if diagnostics_enabled and "backend_artifact_stage" not in phase_starts:
                phase_starts["backend_artifact_stage"] = time.perf_counter()
            if cache and cache_path is not None:
                if diagnostics_enabled and "backend_cache_write" not in phase_starts:
                    phase_starts["backend_cache_write"] = time.perf_counter()
            staged = _stage_backend_output_and_caches(
                project_root,
                backend_output,
                output_artifact,
                emission_origin=backend_emission_origin,
                cache_path=cache_path if cache else None,
                cache_key=cache_key if cache else None,
                stdlib_object_cache_key=(
                    cache_setup.stdlib_object_cache_key if cache else None
                ),
                function_cache_path=function_cache_path if cache else None,
                warnings=warnings,
                artifact_contract=cache_setup.artifact_contract,
                output_already_synced=(
                    skip_module_output_if_synced
                    if daemon_ready and cache and cache_key
                    else None
                ),
                state_path=output_sync_state_path,
                state=output_sync_state,
                output_stat=output_artifact_stat,
            )
            if staged.error is not None:
                return None, _fail(staged.error, json_output, command="build")
            backend_emission_origin = staged.emission_origin
            output_validation = staged.validation
    return _BackendExecutionResult(
        backend_emission_origin=backend_emission_origin,
        output_validation=output_validation,
        backend_daemon_cached=backend_daemon_cached,
        backend_daemon_cache_tier=backend_daemon_cache_tier,
        backend_daemon_health=backend_daemon_health,
    ), None


def _prepare_backend_compile(
    *,
    capture_origin: bool = False,
    diagnostics_enabled: bool,
    phase_starts: dict[str, float],
    cache_report: bool,
    verbose: bool,
    json_output: bool,
    cache_setup: _BackendCacheSetup,
    cache_hit: bool,
    cache_hit_tier: str | None,
    cache_key: str | None,
    function_cache_key: str | None,
    cache_path: Path | None,
    function_cache_path: Path | None,
    project_root: Path,
    warnings: list[str],
    is_wasm: bool,
    split_runtime: bool = False,
    output_artifact: Path,
    linked: bool,
    deterministic: bool,
    profile: BuildProfile,
    runtime_state: _RuntimeArtifactState,
    cargo_timeout: float | None,
    molt_root: Path,
    backend_cargo_profile: str,
    backend_timeout: float | None,
    backend_daemon_config_digest: str | None,
    entry_module: str,
    artifacts_root: Path,
    program: BackendIrProgram,
    _ensure_backend_ir_lease: Callable[[], BackendIrLease],
    held_program: HeldBackendProgram | Callable[[], HeldBackendProgram] | None = None,
    backend_daemon_cached: bool | None,
    backend_daemon_cache_tier: str | None,
    backend_daemon_health: dict[str, Any] | None,
    codegen: CodegenSelection,
    rust_cpu: RustCpuPolicy,
    backend_bin: Path | None = None,
    backend_compiler_fingerprint: str | None = None,
) -> tuple[_PreparedBackendCompile | None, _CliFailure | None]:
    backend_emission_origin = cache_setup.backend_emission_origin
    output_validation = cache_setup.output_validation
    if diagnostics_enabled:
        phase_starts["cache_lookup"] = time.perf_counter()
    cache_enabled = cache_setup.cache_enabled
    target_triple = cache_setup.artifact_contract.target_triple
    if is_wasm:
        try:
            binding = runtime_state.runtime_wasm_codegen_binding
            if binding is None:
                raise ValueError("WASM compilation requires its bound runtime pair")
            binding.verify()
        except (OSError, ValueError) as exc:
            return None, _fail(
                f"The bound runtime WASM generation changed before code generation: {exc}",
                json_output,
                command="build",
            )

    if (verbose or cache_report) and not json_output:
        if not cache_enabled:
            print("Cache: disabled")
        elif cache_key:
            cache_state = "hit" if cache_hit else "miss"
            cache_detail = f" ({cache_key})" if cache_key else ""
            if cache_hit and cache_hit_tier:
                cache_detail = f"{cache_detail} [{cache_hit_tier}]"
            print(f"Cache: {cache_state}{cache_detail}")

    compile_lock = (
        _shared_cache_lock(
            f"compile.{lock_stripe(cache_key)}",
            cache_root=cache_path.parent if cache_path is not None else None,
        )
        if cache_enabled and cache_key is not None
        else nullcontext()
    )
    with compile_lock:
        if not cache_hit and cache_enabled:
            cached_output = _try_cached_backend_candidates(
                project_root=project_root,
                cache_candidates=cache_setup.cache_candidates,
                output_artifact=output_artifact,
                artifact_contract=cache_setup.artifact_contract,
                cache_key=cache_key,
                function_cache_key=function_cache_key,
                cache_path=cache_path,
                stdlib_object_path=cache_setup.stdlib_object_path,
                stdlib_object_cache_key=cache_setup.stdlib_object_cache_key,
                stdlib_object_manifest=cache_setup.stdlib_object_manifest,
                stdlib_modules=cache_setup.stdlib_modules,
                warnings=warnings,
                stdlib_contract_validation_token=(
                    cache_setup.stdlib_contract_validation_token
                ),
            )

            cache_hit = cached_output is not None
            cache_hit_tier = cached_output.tier if cached_output is not None else None
            backend_emission_origin = (
                cached_output.emission_origin if cached_output is not None else None
            )
            if cached_output is not None:
                output_validation = BackendArtifactValidation(
                    cache_setup.artifact_contract, cached_output.identity
                )
        if capture_origin and cache_hit and backend_emission_origin is None:
            return None, _fail(
                "Cached output has no original emission origin; rebuild it with capture before admission",
                json_output,
                command="build",
            )
        if not cache_hit:
            if diagnostics_enabled:
                now = time.perf_counter()
                if "backend_codegen" not in phase_starts:
                    phase_starts["backend_codegen"] = now
                if "backend_prepare" not in phase_starts:
                    phase_starts["backend_prepare"] = now
            prepared_backend_dispatch, prepared_backend_dispatch_error = (
                _prepare_backend_dispatch(
                    capture_origin=capture_origin,
                    native_runtime_codegen_binding=runtime_state.runtime_callable_binding,
                    is_wasm=is_wasm,
                    backend_environment=cache_setup.backend_environment,
                    deterministic=deterministic,
                    profile=profile,
                    cargo_timeout=cargo_timeout,
                    molt_root=molt_root,
                    target_triple=target_triple,
                    backend_cargo_profile=backend_cargo_profile,
                    diagnostics_enabled=diagnostics_enabled,
                    phase_starts=phase_starts,
                    json_output=json_output,
                    backend_daemon_config_digest=backend_daemon_config_digest,
                    warnings=warnings,
                    backend_bin=backend_bin,
                    backend_binary_observation=cache_setup.backend_binary_observation,
                    backend_compiler_fingerprint=backend_compiler_fingerprint,
                    codegen=codegen,
                    rust_cpu=rust_cpu,
                    start_daemon=held_program is None,
                )
            )
            if prepared_backend_dispatch_error is not None:
                return None, prepared_backend_dispatch_error
            assert prepared_backend_dispatch is not None
            if diagnostics_enabled and "backend_dispatch" not in phase_starts:
                phase_starts["backend_dispatch"] = time.perf_counter()
            backend_execution_result, backend_execution_error = (
                _execute_backend_compile(
                    capture_origin=capture_origin,
                    native_runtime_codegen_binding=runtime_state.runtime_callable_binding,
                    cache=cache_enabled,
                    cache_path=cache_path,
                    function_cache_path=function_cache_path,
                    artifacts_root=artifacts_root,
                    is_wasm=is_wasm,
                    diagnostics_enabled=diagnostics_enabled,
                    phase_starts=phase_starts,
                    daemon_ready=prepared_backend_dispatch.daemon_ready,
                    daemon_socket=prepared_backend_dispatch.daemon_socket,
                    project_root=project_root,
                    output_artifact=output_artifact,
                    cache_key=cache_key,
                    function_cache_key=function_cache_key,
                    cache_setup=cache_setup,
                    backend_daemon_config_digest=(
                        prepared_backend_dispatch.backend_daemon_config_digest
                    ),
                    backend_daemon_slot_digest=(
                        prepared_backend_dispatch.backend_daemon_slot_digest
                    ),
                    entry_module=entry_module,
                    program=program,
                    json_output=json_output,
                    warnings=warnings,
                    verbose=verbose,
                    backend_bin=prepared_backend_dispatch.backend_bin,
                    backend_env=prepared_backend_dispatch.backend_env,
                    backend_timeout=backend_timeout,
                    molt_root=molt_root,
                    backend_cargo_profile=backend_cargo_profile,
                    _ensure_backend_ir_lease=_ensure_backend_ir_lease,
                    held_program=held_program,
                    cache_hit=cache_hit,
                    backend_daemon_cached=backend_daemon_cached,
                    backend_daemon_cache_tier=backend_daemon_cache_tier,
                    backend_daemon_health=backend_daemon_health,
                    codegen=codegen,
                )
            )
            if backend_execution_error is not None:
                return None, backend_execution_error
            assert backend_execution_result is not None
            backend_emission_origin = backend_execution_result.backend_emission_origin
            output_validation = backend_execution_result.output_validation
            backend_daemon_cached = backend_execution_result.backend_daemon_cached
            backend_daemon_cache_tier = (
                backend_execution_result.backend_daemon_cache_tier
            )
            backend_daemon_health = backend_execution_result.backend_daemon_health
            backend_daemon_config_digest = (
                prepared_backend_dispatch.backend_daemon_config_digest
            )

    return _PreparedBackendCompile(
        output_validation=output_validation,
        backend_emission_origin=backend_emission_origin,
        cache_enabled=cache_enabled,
        cache_hit=cache_hit,
        cache_hit_tier=cache_hit_tier,
        backend_daemon_cached=backend_daemon_cached,
        backend_daemon_cache_tier=backend_daemon_cache_tier,
        backend_daemon_health=backend_daemon_health,
        backend_daemon_config_digest=backend_daemon_config_digest,
    ), None

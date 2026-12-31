"""``molt build`` as a library call.

`build` checks the request, then runs the three build stages: input
preparation (`build_inputs`), the frontend (`frontend_pipeline`) and the
backend and link (`build_pipeline`). It imports them only when it builds: a
request whose recorded inputs are unchanged ends before any of them loads.
The entrypoint loads `build` only for commands that compile. The existing
build scope owns managed resource use while both validating a cached result
and performing an actual build; a cache hit still skips frontend/backend work.
"""

from __future__ import annotations

from molt.compilation_target import target_name

from molt.compilation_target import TargetKind, is_wasm_target

import functools
import os
import sys
from collections.abc import Generator
from contextlib import contextmanager
from pathlib import Path
from typing import TYPE_CHECKING, Callable

from molt.backend_environment import CodegenSelection, backend_output_requested
from molt import build_record as _build_record
from molt import input_report as _input_report
from molt.input_report import BuildOutputRole
from molt.cli.build_request import BuildRequest
from molt.cli.command_record import (
    compiler_product_roots,
    miss_message,
    recording_command_inputs,
    write_command_record,
)
from molt.cli.output import fail as _fail
from molt.cli.output import reported_warnings as _reported_warnings

if TYPE_CHECKING:
    from molt.build_record_schema_generated import Handoff


def _wasm_cutoff_request(request: BuildRequest) -> bool:
    """The default Wasm target publishes one recorded final-link family."""
    return request.target is TargetKind.WASM and not request.precompile


def _early_cutoff_request(request: BuildRequest) -> bool:
    """Whether this request's build may be recorded for reuse.

    A native binary or JIT build or a qualifying WASM build (`_wasm_cutoff_request`)
    with the cache enabled qualifies. Its actual output selection comes from
    the recorded layout, never from a guessed entry name or project root. A
    request that publishes anything beyond its recorded product family, or
    reads an input no authority reports to the build record, never cuts off.
    """
    capabilities = request.capabilities
    native = request.target is TargetKind.NATIVE
    return not (
        not (native or _wasm_cutoff_request(request))
        or not request.cache
        or request.emit not in ((None, "bin", "jit") if native else (None,))
        or request.emit_ir is not None
        or (native and (request.linked or request.linked_output is not None))
        or request.snapshot
        or request.bolt
        or request.fact_graph_request is not None
        or request.diagnostics
        or request.diagnostics_file is not None
        or request.cache_report
        or request.capture_link_inputs
        or request.audit_log is not None
        # Inputs named by path whose loaders do not yet report to the record.
        or request.type_facts_path is not None
        or request.pgo_profile is not None
        or request.runtime_feedback is not None
        or request.capability_manifest is not None
        or request.sysroot is not None
        or (isinstance(capabilities, str) and Path(capabilities).exists())
        # `ty` under the trust policy is never cached as a compiler proof.
        or request.type_hint_policy == "trust"
        or backend_output_requested()
        or "MOLT_FRONTEND_TIMINGS" in os.environ
        or os.environ.get("MOLT_TRACE_NATIVE_LINK") == "1"
        or os.environ.get("MOLT_BUILD_DIAGNOSTICS")
        or os.environ.get("MOLT_BUILD_DIAGNOSTICS_FILE")
        or os.environ.get("MOLT_CLI_PROFILE", "").strip()
        or os.environ.get("MOLT_EXTERNAL_STATIC_PACKAGES")
    )


def _excluded_read_roots(request: BuildRequest) -> tuple[Path, ...]:
    """The compiler's product roots and the artifacts root of this build."""
    from molt.cli.build_output_layout import _default_build_base
    from molt.cli.project_roots import _find_project_root

    entry = request.file_path
    project_root = _find_project_root(Path(entry) if entry else Path.cwd())
    # Every build's default artifacts root lies under the default base.
    artifacts = (
        Path(request.out_dir).expanduser() / ".molt_build"
        if request.out_dir
        else _default_build_base()
    )
    return (*compiler_product_roots(project_root, request.cache_dir), artifacts)


def _record_build(
    record: Path,
    key: bytes,
    ledger: _build_record.InputLedger,
    request: BuildRequest,
) -> str | None:
    """Write the record of a successful build; returns why none was written.
    A record never fails the build it describes."""
    try:
        output = ledger.output_selections.get(BuildOutputRole.PRIMARY)
        if output is None:
            return "output selection was not reported"
        if request.json_output and (
            ledger.result_json is None
            or ledger.products is None
            or not ledger.products.publication_tokens
        ):
            return "structured result and its products were not reported"
        if request.target is not TargetKind.NATIVE and ledger.products is None:
            return "WASM products were not reported"
        if output.output != request.output:
            return "output selection differs from the build request"
        linked_selection = ledger.output_selections.get(BuildOutputRole.LINKED_WASM)
        if (
            None if linked_selection is None else linked_selection.output
        ) != request.linked_output:
            return "named WASM link output differs from the build request"
        capabilities = request.capabilities
        if isinstance(capabilities, str):
            # Inline capabilities name a file only when one exists there.
            ledger.probe(capabilities, _input_report.resolved_probe(capabilities))
        return write_command_record(
            record,
            key,
            ledger,
            output=output,
            product_roots=_excluded_read_roots(request),
            published_outputs=(
                output.path,
                *(
                    ledger.products.paths()
                    if ledger.products is not None
                    and request.target is not TargetKind.NATIVE
                    else ()
                ),
            ),
        )
    except Exception as error:  # noqa: BLE001 - the build already succeeded
        return f"record failed: {type(error).__name__}: {error}"


@contextmanager
def recording_launcher_build(
    build_function: Callable[[BuildRequest], int],
    handoff: Handoff,
) -> Generator[Callable[[BuildRequest], int]]:
    """Capture the request's first configuration read and its build in one ledger.

    The caller resolves the parsed command inside this scope and invokes its
    yielded build once. Ineligible requests close the recording before building.
    """
    with recording_command_inputs(handoff) as recording:

        def build(request: BuildRequest) -> int:
            if request.verbose:
                print(f"Build record: {miss_message(handoff)}", file=sys.stderr)
            ledger = recording.ledger
            if ledger is None or not _early_cutoff_request(request):
                recording.abandon()
                if request.verbose:
                    reason = (
                        recording.refusal or "request is not eligible for recording"
                    )
                    print(f"Build record not written: {reason}", file=sys.stderr)
                return build_function(request)
            result = build_function(request)
            recording.close_inputs()
            if result == 0:
                reason = _record_build(recording.path, recording.key, ledger, request)
                if request.verbose:
                    print(
                        f"Build record: bound {ledger.bytecode_bound} bytecode "
                        f"caches in {ledger.bytecode_binding_ns / 1e6:.2f} ms",
                        file=sys.stderr,
                    )
                    print(
                        f"Build record: probed {ledger.preferred_probes} preferred "
                        f"import paths in {ledger.preferred_probe_ns / 1e6:.2f} ms",
                        file=sys.stderr,
                    )
                if reason is not None and request.verbose:
                    print(f"Build record not written: {reason}", file=sys.stderr)
            return result

        yield build


def _in_build_scope(
    build_function: Callable[[BuildRequest], int],
) -> Callable[[BuildRequest], int]:
    """Hold the build's claim on its artifacts root for exactly this build."""

    @functools.wraps(build_function)
    def build(request: BuildRequest) -> int:
        from molt.cli.build_output_layout import (
            build_scope,
            resolve_build_output_options,
        )

        try:
            resolve_build_output_options(
                target=request.target,
                trusted=request.trusted,
                split_runtime=request.split_runtime,
                require_linked=request.require_linked,
                linked=request.linked,
                linked_output=request.linked_output,
                emit=request.emit,
            )
        except ValueError as exc:
            return _fail(str(exc), request.json_output, command="build")
        with build_scope() as scope:
            result = build_function(request)
        environment = scope.maintenance_environment
        if environment is not None and not environment.get("MOLT_PROOF_QUEUE"):
            from molt.dx import collect_checkout_state_after_result

            # The maintenance scheduler reads the checkout's controller record
            # and then touches it. Inside a recording that read is an observed
            # input, and the touch would refuse the record.
            _build_record.after_record(
                lambda: collect_checkout_state_after_result(environment, cwd=scope.cwd)
            )
        return result

    return build


@_in_build_scope
def build(request: BuildRequest) -> int:
    from molt.cli.config_resolution import (
        _resolve_build_config,
        resolve_stdlib_profile,
    )

    if request.profile not in {"dev", "release"}:
        return _fail(
            f"Invalid build profile: {request.profile}",
            request.json_output,
            command="build",
        )
    if request.bolt_training_cmd is not None and not request.bolt:
        return _fail(
            "BOLT training command requires BOLT optimization.",
            request.json_output,
            command="build",
        )
    if request.bolt and request.profile != "release":
        return _fail(
            "BOLT requires the release build profile.",
            request.json_output,
            command="build",
        )
    if request.bolt and is_wasm_target(request.target):
        return _fail(
            f"BOLT requires a native Linux ELF target, not {target_name(request.target)!r}.",
            request.json_output,
            command="build",
        )
    # Resolve `stdlib_profile` through the ONE config authority. The CLI
    # dispatcher already resolves it before calling `build()`, but direct
    # library callers may pass `None`; resolving here (honoring the flag value,
    # `MOLT_STDLIB_PROFILE`, the `[tool.molt.build]` config, and the single
    # default) guarantees one concrete value that is passed both to module-graph
    # construction and to the runtime build, so the closure reader and the
    # staticlib selector can never disagree.
    stdlib_profile, _ = resolve_stdlib_profile(
        flag=request.stdlib_profile,
        build_cfg=(
            _resolve_build_config(dict(request.build_config))
            if request.build_config is not None
            else None
        ),
    )
    # Every value this call resolves travels as a parameter. The backend
    # process receives its share in its own environment mapping
    # (CodegenSelection.environment); build() never writes os.environ, so an
    # in-process caller (library use, the batch build server, a test) cannot
    # leak one build's choices into later work.
    codegen = CodegenSelection(
        backend=request.selected_backend(),
        portable=request.portable,
        wasm_profile=(
            request.wasm_profile
            if is_wasm_target(request.target) and request.wasm_profile
            else None
        ),
    )
    if request.file_path and request.module:
        return _fail(
            "Use a file path or --module, not both.",
            request.json_output,
            command="build",
        )

    from molt.cli import build_inputs as _build_inputs
    from molt.cli.cache_fingerprints import _source_tree_fingerprint_transaction

    # The command owns its warnings from the first producer to its exit.
    warnings: list[str] = []
    with (
        _source_tree_fingerprint_transaction(),
        _reported_warnings(warnings, json_output=request.json_output),
    ):
        prepared_build_inputs, prepared_build_inputs_error = (
            _build_inputs._prepare_build_inputs(
                warnings=warnings,
                file_path=request.file_path,
                module=request.module,
                diagnostics=request.diagnostics,
                diagnostics_file=request.diagnostics_file,
                diagnostics_verbosity=request.diagnostics_verbosity,
                json_output=request.json_output,
                target=request.target,
                deterministic=request.deterministic,
                deterministic_warn=request.deterministic_warn,
                sysroot=request.sysroot,
                profile=request.profile,
                pgo_profile=request.pgo_profile,
                runtime_feedback=request.runtime_feedback,
                capabilities=request.capabilities,
                capability_manifest=request.capability_manifest,
                require_signed_manifest=request.require_signed_manifest,
                trusted=request.trusted,
                audit_log=request.audit_log,
                io_mode=request.io_mode,
                respect_pythonpath=request.respect_pythonpath,
                safe_path=request.safe_path,
                lib_paths=request.lib_paths or [],
                python_version=request.python_version,
                build_config=request.build_config,
                codegen=codegen,
                emit=request.emit,
                requires_runtime=request.fact_graph_request is None,
                stdlib_profile=stdlib_profile,
            )
        )
        if prepared_build_inputs_error is not None:
            return prepared_build_inputs_error
        assert prepared_build_inputs is not None
        (
            prepared_build_preamble,
            prepared_build_roots,
            prepared_build_config,
            resolved_build_entry,
        ) = prepared_build_inputs
        from molt.cli import frontend_pipeline as _frontend_pipeline

        prepared_frontend_pipeline_bundle, prepared_frontend_pipeline_error = (
            _frontend_pipeline._prepare_frontend_pipeline(
                prepared_build_preamble=prepared_build_preamble,
                prepared_build_roots=prepared_build_roots,
                prepared_build_config=prepared_build_config,
                resolved_build_entry=resolved_build_entry,
                type_hint_policy=request.type_hint_policy,
                profile=request.profile,
                json_output=request.json_output,
                target=request.target,
                verbose=request.verbose,
                out_dir=request.out_dir,
                trusted=request.trusted,
                split_runtime=request.split_runtime,
                require_linked=request.require_linked,
                linked=request.linked,
                linked_output=request.linked_output,
                emit=request.emit,
                output=request.output,
                emit_ir=request.emit_ir,
                type_facts_path=request.type_facts_path,
                stdlib_profile=stdlib_profile,
                include_modules=request.include_modules,
            )
        )
        if prepared_frontend_pipeline_error is not None:
            return prepared_frontend_pipeline_error
        assert prepared_frontend_pipeline_bundle is not None
        from molt.cli import build_pipeline as _build_pipeline

        return _build_pipeline._run_build_pipeline(
            prepared_build_preamble=prepared_build_preamble,
            prepared_build_roots=prepared_build_roots,
            prepared_build_config=prepared_build_config,
            resolved_build_entry=resolved_build_entry,
            prepared_frontend_pipeline_bundle=prepared_frontend_pipeline_bundle,
            profile=request.profile,
            json_output=request.json_output,
            target=request.target,
            cache_dir=request.cache_dir,
            cache=request.cache,
            cache_report=request.cache_report,
            deterministic=request.deterministic,
            trusted=request.trusted,
            verbose=request.verbose,
            require_linked=request.require_linked,
            capture_link_inputs=request.capture_link_inputs,
            wasm_opt_level=request.wasm_opt_level,
            precompile=request.precompile,
            snapshot=request.snapshot,
            stdlib_profile=stdlib_profile,
            bolt_requested=request.bolt,
            bolt_training_cmd=request.bolt_training_cmd,
            fact_graph_request=request.fact_graph_request,
        )

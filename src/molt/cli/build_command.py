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
from importlib.machinery import (
    BYTECODE_SUFFIXES,
    EXTENSION_SUFFIXES,
    SOURCE_SUFFIXES,
    ExtensionFileLoader,
    ModuleSpec,
    SourceFileLoader,
    SourcelessFileLoader,
)
import os
import time
import sys
from collections.abc import Generator, Mapping
from contextlib import ExitStack, contextmanager
from pathlib import Path
from typing import TYPE_CHECKING, Callable

from molt.backend_environment import CodegenSelection, backend_output_requested
from molt import build_record as _build_record
from molt import input_report as _input_report
from molt.input_report import BuildOutputRole
from molt.cli.build_request import BuildRequest
from molt.cli.output import fail as _fail
from molt.cli.output import reported_warnings as _reported_warnings
from molt.default_paths import _default_molt_cache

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


def _record_target(handoff: Handoff, cache_root: Path) -> Path | str:
    """The agreed record path, or why the launcher cannot record here.

    The native launcher (runtime/molt-launcher) checks the record before any
    Python starts and computes the key and the record path; Python never
    computes either. The record path is an equality fence, not a second
    authority: Python writes only where its own compile-cache selection agrees.
    """
    record = Path(os.fsdecode(handoff.record_path))
    expected = _build_record.record_path(cache_root, handoff.key.hex())
    if record != expected:
        return (
            f"the launcher selected record {record}, the compile cache selects "
            f"{expected}"
        )
    return record


def _miss_message(handoff: Handoff) -> str:
    """The launcher's miss as one line: its kind and path."""
    kind = handoff.miss.name.lower().replace("_", " ")
    detail = os.fsdecode(handoff.miss_detail)
    return f"{kind} {detail}" if detail else kind


def _preferred_paths(module: object, modules: Mapping[str, object]) -> list[str]:
    """Paths the path finder would have chosen before this module's file.

    The finder searches its path entries in order. Within an entry it tries
    the package forms (`name/__init__<suffix>`) before the module forms
    (`name<suffix>`), each in its loaders' suffix order. Any of these paths
    appearing changes resolution. The audit hook probes them for an import
    during the recording; a module imported before it needs them bound here
    (HF-1119). A module the path finder did not load binds none.
    """
    spec = getattr(module, "__spec__", None)
    if not isinstance(spec, ModuleSpec):
        return []
    origin = spec.origin
    if not isinstance(origin, str) or not isinstance(
        spec.loader,
        (ExtensionFileLoader, SourceFileLoader, SourcelessFileLoader),
    ):
        return []
    parent, _, tail = spec.name.rpartition(".")
    search = getattr(modules.get(parent), "__path__", None) if parent else sys.path
    if search is None:
        return []
    # The finder's own loader order: extensions, then sources, then bytecode.
    suffixes = (*EXTENSION_SUFFIXES, *SOURCE_SUFFIXES, *BYTECODE_SUFFIXES)
    hit = os.path.abspath(origin)
    preferred: list[str] = []
    for entry in search:
        if not isinstance(entry, str):
            continue
        root = os.path.abspath(entry or os.curdir)
        package = os.path.join(root, tail)
        package_forms = [os.path.join(package, f"__init__{s}") for s in suffixes]
        forms = [*package_forms, *(os.path.join(root, tail + s) for s in suffixes)]
        before = forms[: forms.index(hit)] if hit in forms else forms
        # An absent ancestor binds every path below it, as a negative lookup
        # binds its nearest missing directory: one probe for a missing entry
        # or a missing package directory instead of one per form.
        if hit not in forms and not os.path.isdir(root):
            preferred.append(root)
        elif package_forms[0] in before and not os.path.isdir(package):
            preferred.append(package)
            preferred.extend(path for path in before if path not in package_forms)
        else:
            preferred.extend(before)
        if hit in forms:
            return preferred
    return []


def _report_executed_code(ledger: _build_record.InputLedger) -> None:
    """Every module this process executed is compiler code the build ran."""
    started_ns = time.monotonic_ns()
    modules = dict(sys.modules)
    preferred: set[str] = set()
    for module in list(modules.values()):
        filename = getattr(module, "__file__", None)
        if isinstance(filename, str):
            ledger.file(filename, _input_report.stat_token(filename), None)
        cached = getattr(module, "__cached__", None)
        spec = getattr(module, "__spec__", None)
        if (
            isinstance(cached, str)
            and cached != filename
            and getattr(type(getattr(spec, "loader", None)), "get_code", None)
            is SourceFileLoader.get_code
        ):
            # Modules loaded before recording can have executed bytecode even
            # though __file__ names the source. Keep both dependencies; cache
            # validation does not prove equality of their executable code, so
            # the cache binds by content: what ran, or, when this build
            # compiled the source, what the next build will load (HF-1117).
            # Only the standard source loader's get_code reads and writes
            # __cached__; under any other loader the path is not an input.
            ledger.bytecode_pending(cached)
        preferred.update(_preferred_paths(module, modules))
    # An input is a path whose state can change resolution or content: these
    # candidates, by name. A package directory's stat token is neither.
    for path in sorted(preferred):
        ledger.probe(path, _input_report.resolved_probe(path))
    ledger.preferred_probes += len(preferred)
    ledger.preferred_probe_ns += time.monotonic_ns() - started_ns


def _guard_profile_roots(compiler_root: Path) -> tuple[Path, ...]:
    """The guard's command-profile log and its incident directory.

    A guarded child appends to the profile log (MOLT_GUARD_PROFILE_LOG, set
    by bench tools and landing gates) and may retain an incident beside it:
    guard custody, never an input of the binary. An installed product has no
    guard tools and writes neither.
    """
    from molt import process_guard

    try:
        guard = process_guard.load_harness_memory_guard(
            None, guard_source_root=compiler_root
        )
    except RuntimeError:
        return ()
    log = guard.command_profile_log_path(os.environ, repo_root=compiler_root)
    return (log, guard.command_profile_incident_dir(log))


def _excluded_read_roots(request: BuildRequest) -> tuple[Path, ...]:
    """Physical paths reserved for caches, scratch files and build products.
    Explicit semantic inputs under them still bind the build record. A source
    checkout, a user directory, the temporary directory and the shared scratch
    root are never excluded: projects live there too. The declared published
    binary is projected separately as one product file."""
    from molt import dx, memory_guard_paths, temporary_artifacts
    from molt.cli import runtime_paths
    from molt.cli.build_output_layout import _default_build_base, _resolve_cache_root
    from molt.cli.project_roots import _find_project_root
    from molt.cli.python_source_closure import python_source_closure_cache_path
    from molt.default_paths import (
        backend_source_identity_cache_root,
        cache_control_root,
        compiler_tooling_cache_root,
        file_digest_cache_path,
        syntax_facts_store_root,
        runtime_wasm_link_input_root,
    )
    from molt.source_root import compiler_source_root

    entry = request.file_path
    project_root = _find_project_root(Path(entry) if entry else Path.cwd())
    # The compiler checkout owns product roots of its own: the runtime builds
    # into its Cargo target, and module caches live in its build state. A
    # guarded child (Cargo, the backend, a linker) leaves custody markers in
    # the guard's state root and a scratch generation that the guard removes
    # when the child ends; the guard follows the same compiler sources
    # (`process_guard`). Each of these once refused every record.
    compiler_root = compiler_source_root()
    # The host frontend and digest readers use the default cache even when
    # the backend selects --cache-dir. A hot-state binding places their
    # physical products outside that logical cache.
    cache = _default_molt_cache()
    digests = file_digest_cache_path(cache)
    roots = [
        cache,
        # Compiler source authorities report their inputs separately from
        # memo files, including when the application has its own cache.
        backend_source_identity_cache_root(compiler_root),
        runtime_wasm_link_input_root(compiler_root),
        python_source_closure_cache_path(
            compiler_root, cache_root=compiler_tooling_cache_root(compiler_root)
        ).parent,
        syntax_facts_store_root(cache.resolve()),
        cache_control_root(cache),
        digests,
        *(
            digests.with_name(digests.name + suffix)
            for suffix in ("-wal", "-shm", "-journal")
        ),
        dx.backend_daemon_socket_dir(project_root, os.environ),
        dx.backend_ir_lease_dir(project_root, os.environ),
        dx.backend_ir_lease_dir(compiler_root, os.environ),
        dx.scratch_root(project_root, os.environ),
        dx.scratch_root(compiler_root, os.environ),
        runtime_paths._build_state_root(project_root),
        runtime_paths._cargo_target_root(project_root),
        runtime_paths._build_state_root(compiler_root),
        runtime_paths._cargo_target_root(compiler_root),
        memory_guard_paths.memory_guard_state_root(compiler_root, os.environ),
        *temporary_artifacts.scratch_roots(compiler_root, os.environ),
        *_guard_profile_roots(compiler_root),
        # The product store of Rust products (native and WASM runtimes, host
        # tools) holds immutable generations named by the identity the
        # recorded inputs select, plus a retention ledger and lock that any
        # checkout's build rewrites. Without an artifact root it lies inside
        # the Cargo targets excluded above.
        dx.product_store_dir(project_root, os.environ),
        dx.product_store_dir(compiler_root, os.environ),
    ]
    backend_cache = _resolve_cache_root(project_root, request.cache_dir)
    if backend_cache != cache:
        roots.extend(
            (
                backend_cache,
                cache_control_root(backend_cache),
                syntax_facts_store_root(backend_cache.resolve()),
            )
        )
    out_dir = request.out_dir
    if out_dir:
        roots.append(Path(out_dir).expanduser() / ".molt_build")
    else:
        # Every build's default artifacts root lies under this base.
        roots.append(_default_build_base())
    return tuple(roots)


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
        _report_executed_code(ledger)
        # The launcher keys the interpreter path as selected; the interpreter
        # it resolves to (a venv's base Python, a replaced binary) is an input.
        ledger.probe(sys.executable, _input_report.resolved_probe(sys.executable))
        interpreter = os.path.realpath(sys.executable)
        ledger.file(interpreter, _input_report.stat_token(interpreter), None)
        capabilities = request.capabilities
        if isinstance(capabilities, str):
            # Inline capabilities name a file only when one exists there.
            ledger.probe(capabilities, _input_report.resolved_probe(capabilities))
        if sys.platform == "darwin":
            # Apple's compiler shims resolve the developer directory in a
            # child process the audit hook cannot see.
            selection = "/var/db/xcode_select_link"
            ledger.probe(selection, _input_report.resolved_probe(selection))
        _build_record.resolve_observed(
            ledger,
            _excluded_read_roots(request),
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
        return _build_record.write_record(record, key, ledger, output=output)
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
    cache_root = _default_molt_cache()
    target = _record_target(handoff, cache_root)
    # `changes` closes after `scope`: held work runs once the ledger is closed
    # and the record is written or given up.
    with ExitStack() as changes, ExitStack() as scope:
        ledger = None
        refusal = target if isinstance(target, str) else None
        if refusal is None:
            if _build_record.enter_build():
                try:
                    ledger = scope.enter_context(
                        _build_record.recording(
                            _build_record.transient_root(cache_root)
                        )
                    )
                except OSError as error:
                    refusal = f"cannot begin recording: {error}"
                else:
                    changes.enter_context(_build_record.holding_changes())
            else:
                refusal = "this process already entered a build-record scope"

        def build(request: BuildRequest) -> int:
            if request.verbose:
                print(f"Build record: {_miss_message(handoff)}", file=sys.stderr)
            if (
                ledger is None
                or isinstance(target, str)
                or not _early_cutoff_request(request)
            ):
                scope.close()
                changes.close()
                if request.verbose:
                    reason = refusal or "request is not eligible for recording"
                    print(f"Build record not written: {reason}", file=sys.stderr)
                return build_function(request)
            result = build_function(request)
            scope.close()
            if result == 0:
                reason = _record_build(target, handoff.key, ledger, request)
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
            changes.close()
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

"""The build record of one command that the native launcher started.

The launcher checks a record before any Python starts, and it names the record
of a miss (`molt.build_record_handoff`). This module captures the inputs of
the command that follows and writes that record: `molt build` and the
toolchain step (`build_toolchain`) are its two writers, and `molt run` binds
its own code here.
"""

from __future__ import annotations

import os
import sys
import time
from collections.abc import Generator, Mapping
from contextlib import ExitStack, contextmanager
from dataclasses import dataclass
from importlib.machinery import (
    BYTECODE_SUFFIXES,
    EXTENSION_SUFFIXES,
    SOURCE_SUFFIXES,
    ExtensionFileLoader,
    ModuleSpec,
    SourceFileLoader,
    SourcelessFileLoader,
)
from pathlib import Path
from typing import TYPE_CHECKING

from molt import build_record, input_report
from molt.build_output_selection import BuildOutputSelection
from molt.default_paths import _default_molt_cache

if TYPE_CHECKING:
    from molt.build_record_schema_generated import Handoff


@dataclass
class CommandRecording:
    """The inputs of one command, from before it reads its configuration."""

    path: Path
    key: bytes
    ledger: build_record.InputLedger | None
    refusal: str | None
    _inputs: ExitStack
    _changes: ExitStack

    def close_inputs(self) -> None:
        self._inputs.close()

    def abandon(self) -> None:
        """Record nothing, and let the held changes run now."""
        self._inputs.close()
        self._changes.close()


@contextmanager
def recording_command_inputs(handoff: Handoff) -> Generator[CommandRecording]:
    """Capture what this process reads, for the record that the launcher named."""
    cache_root = _default_molt_cache()
    target = record_target(handoff, cache_root)
    # `changes` closes after `inputs`: held work runs once the ledger is closed
    # and the record is written or given up.
    with ExitStack() as changes, ExitStack() as inputs:
        ledger = None
        refusal = target if isinstance(target, str) else None
        if refusal is None:
            if build_record.enter_build():
                try:
                    ledger = inputs.enter_context(
                        build_record.recording(build_record.transient_root(cache_root))
                    )
                except OSError as error:
                    refusal = f"cannot begin recording: {error}"
                else:
                    changes.enter_context(build_record.holding_changes())
            else:
                refusal = "this process already entered a build-record scope"
        path = Path() if isinstance(target, str) else target
        yield CommandRecording(path, handoff.key, ledger, refusal, inputs, changes)


def write_command_record(
    record: Path,
    key: bytes,
    ledger: build_record.InputLedger,
    *,
    output: BuildOutputSelection,
    product_roots: tuple[Path, ...],
    published_outputs: tuple[Path, ...],
) -> str | None:
    """Bind the code and the interpreter that ran, then write the record."""
    report_executed_code(ledger)
    # The launcher keys the interpreter path as selected; the interpreter
    # it resolves to (a venv's base Python, a replaced binary) is an input.
    ledger.probe(sys.executable, input_report.resolved_probe(sys.executable))
    interpreter = os.path.realpath(sys.executable)
    ledger.file(interpreter, input_report.stat_token(interpreter), None)
    if sys.platform == "darwin":
        # Apple's compiler shims resolve the developer directory in a
        # child process the audit hook cannot see.
        selection = "/var/db/xcode_select_link"
        ledger.probe(selection, input_report.resolved_probe(selection))
    build_record.resolve_observed(
        ledger, product_roots, published_outputs=published_outputs
    )
    return build_record.write_record(record, key, ledger, output=output)


def record_target(handoff: Handoff, cache_root: Path) -> Path | str:
    """The agreed record path, or why the launcher cannot record here.

    The native launcher (runtime/molt-launcher) checks the record before any
    Python starts and computes the key and the record path; Python never
    computes either. The record path is an equality fence, not a second
    authority: Python writes only where its own compile-cache selection agrees.
    """
    record = Path(os.fsdecode(handoff.record_path))
    expected = build_record.record_path(cache_root, handoff.key.hex())
    if record != expected:
        return (
            f"the launcher selected record {record}, the compile cache selects "
            f"{expected}"
        )
    return record


def miss_message(handoff: Handoff) -> str:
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


def report_executed_code(ledger: build_record.InputLedger) -> None:
    """Every module this process executed is compiler code the build ran."""
    started_ns = time.monotonic_ns()
    modules = dict(sys.modules)
    preferred: set[str] = set()
    for module in list(modules.values()):
        filename = getattr(module, "__file__", None)
        if isinstance(filename, str):
            ledger.file(filename, input_report.stat_token(filename), None)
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
        ledger.probe(path, input_report.resolved_probe(path))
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


def compiler_product_roots(
    project_root: Path, cache_dir: str | None = None
) -> tuple[Path, ...]:
    """Physical paths reserved for caches, scratch files and build products.
    Explicit semantic inputs under them still bind the build record. A source
    checkout, a user directory, the temporary directory and the shared scratch
    root are never excluded: projects live there too. The declared published
    binary is projected separately as one product file."""
    from molt import dx, memory_guard_paths, temporary_artifacts
    from molt.cli import runtime_paths
    from molt.cli.build_output_layout import _resolve_cache_root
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
    backend_cache = _resolve_cache_root(project_root, cache_dir)
    if backend_cache != cache:
        roots.extend(
            (
                backend_cache,
                cache_control_root(backend_cache),
                syntax_facts_store_root(backend_cache.resolve()),
            )
        )
    return tuple(roots)

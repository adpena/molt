"""The archive of the standard library's own C modules.

Molt compiles them from the pinned CPython text, as a part of its runtime
build. This module is the one place that decides which target gets them, keys
the archive and builds it. See "The pinned C archive" in
docs/spec/areas/compat/plans/stdlib_source/design.md.
"""

from __future__ import annotations

import hashlib
import os
import platform
import re
import shutil
from collections.abc import Collection
from pathlib import Path

from molt._stdlib_members_generated import STDLIB_INDEX, CModule, ReleaseIndex
from molt._wasm_runtime_exports import cpython_abi_link_exports
from molt.c_api_headers import c_api_header_closure
from molt.cargo_execution_policy import (
    cargo_profile_directory,
    source_build_disabled_reason,
)
from molt.cli.artifact_state import _runtime_fingerprint_path
from molt.cli.atomic_io import _atomic_copy_file
from molt.cli.build_locks import _build_lock
from molt.cli.cargo_build_reads import (
    build_script_out_dir,
    cargo_build_reads,
    uncovered_build_inputs,
)
from molt.cli.cargo_execution import _cargo_build_env, _run_resolved_cargo_plan
from molt.cli.command_runtime import _run_completed_command
from molt.cli.diagnostic_text import cargo_failure_summary
from molt.cli.models import PinnedCArchive, PinnedCPlan
from molt.cli.native_symbol_inspection import _native_archive_global_symbol_facts
from molt.cli.runtime_build_identity import resolve_stdlib_c_build_identity
from molt.cli.runtime_cargo_plan import RuntimeCargoPlan, resolve_runtime_cargo_plan
from molt.cli.runtime_fingerprints import (
    _runtime_artifact_fingerprint_matches,
    _write_runtime_fingerprint,
)
from molt.cli.runtime_identity_schema import (
    RuntimeBuildIdentity,
    runtime_build_fingerprint,
)
from molt.cli.runtime_paths import _cargo_target_root
from molt.cli.runtime_source_closure import stdlib_c_source_paths
from molt.cli.runtime_wasm_build_support import _wasm_cargo_toolchain_input_paths
from molt.cli.source_extension_link_requirements import (
    SourceExtensionLinkInput,
    SourceExtensionLinkRequirements,
)
from molt.cli.source_extension_target import (
    SourceExtensionLinkDialect,
    source_extension_link_dialect,
)
from molt.compilation_target import Target, artifact_triple, resolve_artifact_target
from molt.c_api_symbols import is_cpython_abi_link_symbol
from molt.cpython_private_header import write_private_headers
from molt.file_hashing import _sha256_file
from molt.native_target import NativeTargetSpec
from molt.stdlib_sources import pinned_c_digest, source_index, verified_c_sources
from molt.target_python import TargetPythonVersion

_PACKAGE = "molt-stdlib-c"
_ARCHIVE = "libmolt_stdlib_c.a"
_HEADERS = "molt-stdlib-c-headers"
# A cell enters when its differential has passed there (HF-1350). In every other
# cell the module has no provider, and an import raises ModuleNotFoundError.
_QUALIFIED_CELLS = frozenset(
    {
        ("aarch64-unknown-linux-gnu", "bin", "cranelift"),
        ("aarch64-unknown-linux-gnu", "bin", "llvm"),
        ("wasm32-wasip1", "linked", "llvm"),
    }
)
_C_IMPORT = re.compile(r"\b_?PyImport_(?:Import\w*|Get(?:ModuleAttr|Attr)\w*)\s*\(\s*")
_C_LITERAL = re.compile(r'"([A-Za-z0-9_.]+)"')


def pinned_c_modules(
    target: Target,
    target_python: TargetPythonVersion,
    *,
    emit: str,
    linked: bool,
    backend: str,
) -> ReleaseIndex | None:
    """The release whose C modules this build may link, or None."""
    artifact = artifact_triple(resolve_artifact_target(target))
    cell = (artifact, "linked" if linked else emit, backend)
    index = STDLIB_INDEX.get(target_python.short)
    if cell not in _QUALIFIED_CELLS or index is None or not index.c_modules:
        return None
    return index


def pinned_c_plan(index: ReleaseIndex, reached: Collection[str]) -> PinnedCPlan | None:
    modules = tuple(sorted(set(index.c_modules) & set(reached)))
    if not modules:
        return None
    return PinnedCPlan(index.release, pinned_c_digest(index), modules)


def _check_literal_imports(name: str, row: CModule, sources: Path) -> None:
    """Discovery roots what the row lists, so the text must import exactly that."""
    found: set[str] = set()
    for relative in (row.source, *row.includes):
        text = (sources / relative).read_text(encoding="utf-8")
        for call in _C_IMPORT.finditer(text):
            literal = _C_LITERAL.match(text, call.end())
            if literal is None:
                line = text.count("\n", 0, call.start()) + 1
                raise ValueError(
                    f"{relative}:{line}: {name} imports a module by a name that is "
                    "not a literal, so the program's modules are not known"
                )
            found.add(literal[1])
    if found != set(row.runtime_imports):
        raise ValueError(
            f"the row of {name} lists the imports {sorted(row.runtime_imports)}, "
            f"and its C text makes {sorted(found)}"
        )


def _write_headers(
    root: Path, project_root: Path, index: ReleaseIndex, c: Path
) -> None:
    """Replace the private-name headers of every module."""
    short = index.release.rpartition(".")[0]
    abi = project_root / "runtime/molt-cpython-abi/include"
    include = project_root / "include/molt"
    sdk = c_api_header_closure(
        abi / "Python.h",
        include_dirs=(
            include / "python-versions" / short,
            abi,
            include / "shared",
            include,
        ),
    )
    if root.exists():
        shutil.rmtree(root)
    for name, row in index.c_modules.items():
        _check_literal_imports(name, row, c)
        write_private_headers(
            root / name,
            include=c / "Include",
            sources=[c / path for path in (row.source, *row.includes)],
            sdk_headers=sdk,
        )


def _system_include_roots(plan: RuntimeCargoPlan) -> tuple[Path, ...]:
    """The directories where the plan's own C compiler finds its headers."""
    wasi = plan.wasi_c_abi
    compiler = (
        [str(plan.tools["cc"])]
        if wasi is None
        else [str(wasi.driver), "--no-default-config", "--sysroot", str(wasi.sysroot)]
    )
    result = _run_completed_command(
        [*compiler, "-E", "-v", "-x", "c", os.devnull],
        env=plan.environment,
        cwd=None,
        capture_output=True,
        memory_guard_prefix="MOLT_BUILD",
        timeout=60,
    )
    _, found, rest = result.stderr.partition("#include <...> search starts here:\n")
    listed, ended, _ = rest.partition("End of search list.")
    if result.returncode or not found or not ended:
        raise ValueError(f"{compiler[0]} did not report its include directories")
    # Apple's compiler marks a framework directory after its path.
    return tuple(Path(line.strip()) for line in listed.splitlines() if " (" not in line)


def ensure_stdlib_c_archive(
    pinned: PinnedCPlan,
    *,
    project_root: Path,
    target: Target,
    cargo_profile: str,
    cargo_timeout: float | None,
    json_output: bool,
) -> PinnedCArchive:
    """Build or reuse the archive, and ask the link for the reached modules."""
    artifact = resolve_artifact_target(target)
    triple = artifact_triple(artifact)
    cargo_target = (
        artifact.cargo_target if isinstance(artifact, NativeTargetSpec) else triple
    )
    index = source_index(pinned.release)
    sources = verified_c_sources(project_root, pinned.release)
    target_root = _cargo_target_root(project_root)
    headers = target_root / _HEADERS
    env = _cargo_build_env()
    env["CARGO_TARGET_DIR"] = str(target_root)
    env["MOLT_STDLIB_C_SOURCES"] = str(sources)
    env["MOLT_STDLIB_C_HEADERS"] = str(headers)
    env["MOLT_STDLIB_C_PYTHON"] = pinned.release.rpartition(".")[0]
    env["MOLT_STDLIB_C_MODULES"] = "\n".join(
        f"{name}={row.source}" for name, row in sorted(index.c_modules.items())
    )
    command = [env.get("CARGO", "cargo"), "rustc", "--package", _PACKAGE, "--lib"]
    command += ["--profile", cargo_profile, "--message-format=json-render-diagnostics"]
    if cargo_target is not None:
        command += ["--target", cargo_target]
    plan = resolve_runtime_cargo_plan(
        project_root,
        env=env,
        cargo_command=command,
        requested_target=cargo_target,
    )
    source_paths = stdlib_c_source_paths(project_root)
    profile_root = target_root / triple / cargo_profile_directory(cargo_profile)
    # The archive of one release never replaces that of another.
    archive = profile_root / f"stdlib-c-{pinned.release}" / _ARCHIVE
    fingerprint_path = _runtime_fingerprint_path(
        project_root,
        archive,
        cargo_profile,
        f"{triple}.stdlib-c-{pinned.release}",
    )

    def identity() -> RuntimeBuildIdentity:
        return resolve_stdlib_c_build_identity(
            project_root,
            cargo_plan=plan,
            cargo_profile=cargo_profile,
            target_triple=cargo_target,
            source_paths=source_paths,
            inputs={
                "python": pinned.release,
                "sources": pinned.digest,
                "modules": env["MOLT_STDLIB_C_MODULES"],
                "bridge_exports": hashlib.sha256(
                    "\n".join(sorted(cpython_abi_link_exports())).encode("ascii")
                ).hexdigest(),
                "libc": "-".join(platform.libc_ver()),
            },
        )

    with _build_lock(project_root, "runtime.stdlib-c"):
        before = identity()
        fingerprint = runtime_build_fingerprint(before)
        if _runtime_artifact_fingerprint_matches(
            archive,
            fingerprint,
            fingerprint_path,
            environment=plan.environment,
            require_artifact_digest=True,
        ):
            return _link_requirements(archive, pinned.modules, triple)
        if reason := source_build_disabled_reason("the standard library C archive"):
            raise ValueError(reason)
        _write_headers(headers, project_root, index, sources)
        build = _run_resolved_cargo_plan(
            plan,
            timeout=cargo_timeout,
            json_output=json_output,
            label="Standard library C build",
        )
        if build.returncode != 0:
            raise ValueError(
                f"the C build of {', '.join(sorted(index.c_modules))} failed: "
                + cargo_failure_summary(
                    limit=4000,
                    cargo_stdout=build.stdout,
                    cargo_stderr=build.stderr,
                    fallback=f"Cargo exited with code {build.returncode}",
                )
            )
        reads = cargo_build_reads(
            build.stdout,
            workspace_root=project_root,
            dep_info_base=project_root,
            product_roots=tuple(
                Path(plan.environment[name])
                for name in ("CARGO_TARGET_DIR", "CARGO_BUILD_BUILD_DIR")
                if plan.environment.get(name)
            ),
            # The identity holds the pins of the first root and the compiler of
            # the others.
            toolchain_roots=(
                sources,
                *_system_include_roots(plan),
                *_wasm_cargo_toolchain_input_paths(plan),
            ),
            environment=plan.environment,
        )
        uncovered = uncovered_build_inputs(
            reads, project_root, source_paths, identity="standard library C"
        )
        if uncovered is not None:
            raise ValueError(uncovered)
        # The bytes that the compiler read are the pinned bytes, before and after.
        verified_c_sources(project_root, pinned.release)
        if identity() != before:
            raise ValueError("the inputs of the standard library C build changed")
        archive.parent.mkdir(parents=True, exist_ok=True)
        _atomic_copy_file(
            build_script_out_dir(build.stdout, _PACKAGE) / _ARCHIVE, archive
        )
        fingerprint_path.parent.mkdir(parents=True, exist_ok=True)
        _write_runtime_fingerprint(
            fingerprint_path,
            fingerprint,
            artifact=archive,
            cargo_environment=reads.environment,
        )
        return _link_requirements(archive, pinned.modules, triple)


def _link_requirements(
    archive: Path, modules: tuple[str, ...], triple: str
) -> PinnedCArchive:
    """The link takes only the objects whose `PyInit` the program names.

    The bridge names come from the objects, so no list of them can go stale.
    """
    macho = source_extension_link_dialect(triple) is SourceExtensionLinkDialect.MACHO
    prefix = "_PyInit_" if macho else "PyInit_"
    entries = frozenset(f"PyInit_{name}" for name in modules)
    facts = _native_archive_global_symbol_facts(archive, target_triple=triple)
    reached = [
        member.symbols
        for member in facts.members or ()
        if member.symbols.defined & entries
    ]
    if missing := entries.difference(*(symbols.defined for symbols in reached)):
        raise ValueError(f"The archive does not define {sorted(missing)}")
    undefined = frozenset().union(*(symbols.undefined for symbols in reached))
    # Each stdlib profile of the runtime has the whole bridge, so one check is for
    # all of them.
    exports = cpython_abi_link_exports()
    required = undefined.difference(*(symbols.defined for symbols in reached))
    if unexported := {
        name for name in required - exports if is_cpython_abi_link_symbol(name)
    }:
        raise ValueError(
            f"The C of {', '.join(modules)} needs {sorted(unexported)}, which Molt's "
            "C API does not export"
        )
    return PinnedCArchive(
        SourceExtensionLinkRequirements(
            triple,
            (SourceExtensionLinkInput(str(archive), _sha256_file(archive)),),
            tuple(sorted(prefix + name for name in modules)),
        ),
        undefined & exports,
    )

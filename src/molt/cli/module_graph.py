"""The import plan of one build: the compiler's held filesystem revision (C2).

The compiler's filesystem stage selects every source, refused provider,
namespace package and native artifact the program reaches, and plans their
lowering. This module states the build's provider policy for that stage,
answers the sources it leaves undiagnosed, and projects its answer for the
Python lowering driver. It derives nothing the stage already decided.
"""

from __future__ import annotations

import hashlib
import os
import stat
import sys
from collections.abc import Collection, Mapping, Sequence
from dataclasses import replace
from pathlib import Path
from types import MappingProxyType
from typing import TYPE_CHECKING, NamedTuple

from molt import input_report
from molt._python_release_generated import CPYTHON_C_MODULES, CPYTHON_RELEASES
from molt.backend_protocol_generated import (
    ProgramEntrySelector,
    ProgramFilesystemInputs,
    ProgramFilesystemResult,
    ProgramFixedProvider,
    ProgramImportRedirects,
    ProgramImportWriter,
    ProgramLoweringPlan,
    ProgramNamespacePremise,
    ProgramNativeSupport,
    ProgramRefusedSource,
    ProgramRoot,
    ProgramRootKind,
    ProgramRootPath,
    ProgramSdkMember,
    ProgramSdkSearch,
    ProgramSourceAlias,
    ProgramSourceAssessment,
    ProgramSyntaxDiagnostic,
    ProgramSyntaxErrorKind,
    ProgramSyntaxLocation,
    ProgramSyntaxOverride,
    ProgramUndiagnosedSource,
    StringBound,
    UpstreamStdlib,
)
from molt._intrinsic_symbols import INTRINSIC_RUNTIME_ROOTS
from molt.cli.module_registry import runtime_builtin_kind
from molt.cli import module_resolution as _module_resolution
from molt.cli import module_source as _module_source
from molt.cli import module_stdlib_policy as _module_stdlib_policy
from molt.cli.cache_fingerprints import _source_tree_fingerprint_transaction
from molt.cli.external_native import (
    _external_native_artifact_error_summary,
    _NativeArtifactCatalog,
)
from molt.cli.models import (
    ModuleExecutionKind,
    ModuleReason,
    ModuleSourceRole,
    ModuleSyntaxErrorInfo,
    RuntimeImportMachinery,
    _ExternalPackageNativeArtifactPlan,
    _ImportAdmissionPolicy,
    _ImportPlan,
    _ModuleGraphMetadata,
    _ResolvedBuildEntry,
)
from molt.cli.syntax_facts import identity_words, source_key
from molt.python_module_names import module_prefixes
from molt.compilation_target import Target, is_wasm_target
from molt.compiler_analysis.python_binding_facts import ResolvedInitializer
from molt.compiler_analysis.python_import_redirects import (
    ImportRedirects,
    ImportWriter,
    import_redirects,
)
from molt.compiler_analysis.python_namespace_graph import PythonNamespacePremise
from molt.compiler_analysis.python_source_keys import PythonSourceKey
from molt.compiler_analysis.python_string_facts import PythonStringBound
from molt.compiler_distribution import installed_compiler
from molt.source_root import compiler_source_root
from molt.target_python import TargetPythonVersion, diagnose_rejected_source
from molt.typed_cache import typed_cache

if TYPE_CHECKING:
    from molt.cli.syntax_facts import SyntaxFactsTable
    from molt.frontend.lowering.exception_lowering import SyntaxErrorName


# The runtime roots the import protocol's Rust body imports (manifest
# `runtime_roots` of `molt_importlib_import_transaction`, bedrock §13 D6):
# the meta-path walk warns through `_warnings` as CPython's `_find_spec`
# does, the archive path hook imports `zipimport` and file hits use the
# `importlib.machinery` loaders. The protocol also reads `sys`, a
# runtime-builtin row that every build admits by its kind. A root's package
# parents come first: the plan is closed under package parents.
_RUNTIME_IMPORT_SUPPORT_ROOT_MODULES = tuple(
    dict.fromkeys(
        ".".join(root.split(".")[:depth])
        for root in INTRINSIC_RUNTIME_ROOTS["molt_importlib_import_transaction"]
        if runtime_builtin_kind(root) != "runtime_builtin"
        for depth in range(1, root.count(".") + 2)
    )
)


# Bodies that implement the protocol: their own imports do not make a
# program need it. The importlib package holds the machinery root.
_RUNTIME_IMPORT_PROTOCOL_IMPLEMENTATION_MODULES = frozenset(
    {
        "builtins",
        "_intrinsics",
        *_RUNTIME_IMPORT_SUPPORT_ROOT_MODULES,
        "importlib",
        "importlib.abc",
        "importlib.util",
    }
)


ENTRY_OVERRIDE_SPAWN = "multiprocessing.spawn"

# Submodules of supported packages that target platforms Molt does not
# support (Emscripten/Pyodide). The stage never opens them.
PLATFORM_EXCLUDED_SUBMODULES = ("urllib3.contrib.emscripten",)


def _build_module_lowering_metadata(
    module_graph: Mapping[str, Path],
    *,
    entry_module: str,
    entry_execution_kind: ModuleExecutionKind,
) -> tuple[
    dict[str, str],
    dict[str, bool],
    dict[str, ModuleExecutionKind],
]:
    logical_source_path_by_module: dict[str, str] = {}
    module_is_package_by_module: dict[str, bool] = {}
    module_execution_kind_by_module: dict[str, ModuleExecutionKind] = {}
    toolchain_root = _module_resolution._toolchain_package_root()
    for module_name in sorted(module_graph):
        module_path = module_graph[module_name]
        # The one path the module's compiled code reports (HF-372).
        logical_source_path_by_module[module_name] = toolchain_root.logical_source_path(
            module_path
        )
        module_is_package_by_module[module_name] = module_path.name == "__init__.py"
        # Only the entry runs as __main__. Its kind is the one fact lowering
        # reads for __main__ semantics, so imported modules never carry the
        # entry's name and every program shares their lowered form.
        module_execution_kind_by_module[module_name] = (
            entry_execution_kind if module_name == entry_module else "imported"
        )
    return (
        logical_source_path_by_module,
        module_is_package_by_module,
        module_execution_kind_by_module,
    )


def _build_frontend_module_costs(
    module_names: Collection[str],
    *,
    module_sources: Mapping[str, str] | None = None,
    module_source_catalog: _module_source._ModuleSourceCatalog | None = None,
    module_graph: Mapping[str, Path] | None = None,
    module_deps: Mapping[str, set[str]],
) -> dict[str, float]:
    module_costs: dict[str, float] = {}
    for module_name in sorted(module_names):
        source_size = 0
        if module_source_catalog is not None:
            source_size = module_source_catalog.source_size(
                module_name,
                module_graph.get(module_name) if module_graph is not None else None,
            )
        elif module_sources is not None:
            source_size = len(module_sources.get(module_name, ""))
        source_cost = max(1.0, float(source_size))
        dep_cost = float(max(0, len(module_deps.get(module_name, set()))) * 512)
        module_costs[module_name] = source_cost + dep_cost
    return module_costs


@_source_tree_fingerprint_transaction()
def _build_module_graph_metadata(
    module_graph: Mapping[str, Path],
    *,
    stdlib_root: Path,
    upstream_root: Path | None = None,
    entry_module: str,
    entry_execution_kind: ModuleExecutionKind,
    namespace_portions_by_module: Mapping[str, tuple[str, ...]],
    module_sources: Mapping[str, str] | None = None,
    module_source_catalog: _module_source._ModuleSourceCatalog | None = None,
    module_deps: Mapping[str, set[str]] | None = None,
    namespace_premise_by_module: Mapping[str, PythonNamespacePremise] | None = None,
    demanded_callables_by_module: (
        Mapping[str, frozenset[PythonSourceKey]] | None
    ) = None,
) -> _ModuleGraphMetadata:
    (
        logical_source_path_by_module,
        module_is_package_by_module,
        module_execution_kind_by_module,
    ) = _build_module_lowering_metadata(
        module_graph,
        entry_module=entry_module,
        entry_execution_kind=entry_execution_kind,
    )
    frontend_module_costs = None
    if module_deps is not None and (
        module_sources is not None or module_source_catalog is not None
    ):
        frontend_module_costs = _build_frontend_module_costs(
            module_graph,
            module_sources=module_sources,
            module_source_catalog=module_source_catalog,
            module_graph=module_graph,
            module_deps=module_deps,
        )
    # This is source-provider provenance, not a module-name classification or
    # a target-runtime filesystem root. Reuse the resolved compile source role
    # everywhere downstream, including cache identities and registry flags.
    from molt.logical_source_paths import toolchain_logical_path

    provider_root = stdlib_root.resolve()
    source_roles: dict[str, ModuleSourceRole] = {}
    for name, path in module_graph.items():
        physical = path.resolve()
        if upstream_root is not None and physical.is_relative_to(upstream_root):
            source_roles[name] = "stdlib"
            logical_source_path_by_module[name] = toolchain_logical_path(
                ("stdlib", *physical.relative_to(upstream_root).parts)
            )
        else:
            source_roles[name] = (
                "stdlib" if physical.is_relative_to(provider_root) else "user"
            )
    return _ModuleGraphMetadata(
        namespace_premise_by_module=MappingProxyType(
            dict(namespace_premise_by_module or {})
        ),
        demanded_callables_by_module=MappingProxyType(
            dict(demanded_callables_by_module or {})
        ),
        module_source_role_by_module=MappingProxyType(source_roles),
        logical_source_path_by_module=MappingProxyType(logical_source_path_by_module),
        namespace_portions_by_module=MappingProxyType(
            dict(namespace_portions_by_module)
        ),
        module_is_package_by_module=MappingProxyType(module_is_package_by_module),
        module_execution_kind_by_module=MappingProxyType(
            module_execution_kind_by_module
        ),
        frontend_module_costs=(
            MappingProxyType(frontend_module_costs)
            if frontend_module_costs is not None
            else None
        ),
    )


def _sdk_members(stdlib_root: Path) -> tuple[ProgramSdkMember, ...] | None:
    """An installed compiler's stdlib members, as its release manifest pins
    them. The compiler admits each reached member against its digest, and an
    unlisted file under the SDK root is refused. A source checkout has no
    inventory; its stdlib is ordinary source."""
    installed = installed_compiler(compiler_source_root())
    if installed is None:
        return None
    prefix = stdlib_root.relative_to(installed.source_root.resolve()).as_posix() + "/"
    return tuple(
        ProgramSdkMember(
            relative_path=entry["path"].removeprefix(prefix),
            sha256=tuple(bytes.fromhex(entry["sha256"])),
        )
        for entry in installed.files
        if entry["path"].startswith(prefix)
    )


class _UpstreamLib(NamedTuple):
    """The location of the compiler's pinned CPython release."""

    release: str
    lib: Path

    def declaration(self, root: int) -> UpstreamStdlib:
        return UpstreamStdlib(release=self.release, root=root)


@typed_cache(maxsize=None)
def _upstream_lib(target_python: TargetPythonVersion) -> _UpstreamLib:
    from molt.stdlib_sources import upstream_lib

    release = ".".join(map(str, CPYTHON_RELEASES[target_python.short][:3]))
    return _UpstreamLib(
        release=release,
        lib=upstream_lib(compiler_source_root(), release),
    )


# The pure WASM profile's runtime serves only its registry; the Python import
# machinery's roots are admitted only where the target runs that machinery.
def _filesystem_inputs(
    *,
    resolved_build_entry: _ResolvedBuildEntry,
    import_admission_policy: _ImportAdmissionPolicy,
    native_artifact_catalog: _NativeArtifactCatalog,
    stdlib_root: Path,
    target: Target,
    target_python: TargetPythonVersion,
    stdlib_allowlist: Collection[str],
    include_modules: Sequence[str],
    runtime_import_machinery: RuntimeImportMachinery,
    normal_none_intrinsics: int,
) -> ProgramFilesystemInputs:
    """Supply admitted inputs. Rust orders roots and resolves providers."""
    stdlib_root = stdlib_root.resolve()
    module_roots = list(dict.fromkeys(resolved_build_entry.module_roots))
    roots = list(dict.fromkeys([*module_roots, stdlib_root]))
    toolchain_sources = stdlib_root.parent.parent
    aliases = [
        *resolved_build_entry.module_root_aliases,
        # ``molt.stdlib.X`` names the SDK's own ``X``.
        ("molt.stdlib", stdlib_root),
    ]
    providers = (
        tuple(
            ProgramFixedProvider(
                name=name,
                kind="policy_excluded",
                sha256=None,
                python_exports=(),
                runtime_imports=(),
            )
            for name in PLATFORM_EXCLUDED_SUBMODULES
        )
        + tuple(
            ProgramFixedProvider(
                name=artifact.module,
                kind="native_artifact",
                sha256=tuple(bytes.fromhex(artifact.extension_sha256)),
                python_exports=artifact.python_exports,
                runtime_imports=artifact.runtime_python_import_modules,
            )
            for artifact in native_artifact_catalog.providers
        )
        + tuple(
            ProgramFixedProvider(
                name=refusal.module,
                kind="refused_native_artifact",
                sha256=None,
                python_exports=(),
                runtime_imports=(),
            )
            for refusal in native_artifact_catalog.refusals
        )
    )
    support_sources = _ExternalPackageNativeArtifactPlan(
        artifacts=native_artifact_catalog.providers
    ).support_sources()
    # The manifest pins each support source; the compiler roots those of
    # reached artifacts and slices them to the exports they provide.
    native_support = tuple(
        ProgramNativeSupport(
            artifact=tuple(bytes.fromhex(artifact.extension_sha256)),
            module=module,
            path=str(path),
            digest=tuple(bytes.fromhex(digest)),
            exports=tuple(
                sorted(
                    {
                        export.name
                        for export in artifact.callable_exports
                        if export.provider_module == module
                    }
                )
            ),
        )
        for artifact, module, path, digest in support_sources
    )
    image_scope = resolved_build_entry.image_scope
    assert image_scope is not None
    selector = (
        ProgramEntrySelector(kind="file", value=str(resolved_build_entry.source_path))
        if image_scope.entry_execution_kind == "script"
        else ProgramEntrySelector(
            kind="module", value=resolved_build_entry.entry_module
        )
    )
    # Indices preserve the order of each search scope. An alias admits
    # only its package, even if its directory is also a search root.
    slots = {
        directory: index
        for index, directory in enumerate(
            dict.fromkeys(
                (
                    *roots,
                    *import_admission_policy.program_roots,
                    *import_admission_policy.external_roots,
                    toolchain_sources,
                )
            )
        )
    }
    directories = tuple(
        ProgramRoot(
            path=str(directory),
            kind=(
                "stdlib"
                if directory == stdlib_root
                else "program"
                if directory in import_admission_policy.program_roots
                else "external"
                if directory in import_admission_policy.external_roots
                else "search"
            ),
        )
        for directory in slots
    )
    upstream = _upstream_lib(target_python)
    alias_roots = tuple(
        ProgramRoot(path=str(path), kind="alias") for _, path in aliases
    )
    return ProgramFilesystemInputs(
        cwd=str(Path.cwd().resolve()),
        selectors=(selector,),
        roots=directories
        + alias_roots
        + (ProgramRoot(path=str(upstream.lib), kind="upstream"),),
        search=tuple(slots[path] for path in roots),
        sdk_search=ProgramSdkSearch(
            stdlib_modules=tuple(sorted(stdlib_allowlist)),
            extension_modules=tuple(sorted(CPYTHON_C_MODULES[target_python.short])),
            toolchain_package="molt",
            guest_sources=tuple(
                ".".join(root.relative_to(toolchain_sources).with_suffix("").parts)
                for root in _module_resolution._runtime_owned_module_roots(stdlib_root)
            ),
            regression_package="test",
            regression_data="test.tokenizedata",
            use_checkout_tests=bool(os.environ.get("MOLT_REGRTEST_CPYTHON_DIR")),
        ),
        aliases=tuple(
            ProgramSourceAlias(package=name, root=index)
            for index, (name, _) in enumerate(aliases, start=len(directories))
        ),
        external_packages=tuple(
            sorted(import_admission_policy.admitted_external_packages)
        ),
        stdlib_members=_sdk_members(stdlib_root),
        upstream_stdlib=upstream.declaration(len(directories) + len(alias_roots)),
        explicit_roots=tuple(include_modules),
        core_roots=_module_stdlib_policy._core_stdlib_module_names(),
        spawn_root=None if is_wasm_target(target) else ENTRY_OVERRIDE_SPAWN,
        machinery_roots=(
            _RUNTIME_IMPORT_SUPPORT_ROOT_MODULES
            if runtime_import_machinery is RuntimeImportMachinery.PYTHON
            else ()
        ),
        machinery_implementation=tuple(
            sorted(_RUNTIME_IMPORT_PROTOCOL_IMPLEMENTATION_MODULES)
        ),
        providers=providers,
        native_source_packages=tuple(
            sorted(import_admission_policy.native_artifact_source_packages)
        ),
        native_support=native_support,
        normal_none_intrinsics=identity_words(normal_none_intrinsics),
        canonical_imports=True,
        diagnostic_authority=_diagnostic_authority(target_python),
        assessments=(),
    )


_SYNTAX_KINDS: Mapping[SyntaxErrorName, ProgramSyntaxErrorKind] = {
    "SyntaxError": "syntax",
    "IndentationError": "indentation",
    "TabError": "tab",
}
_SYNTAX_NAMES = {kind: name for name, kind in _SYNTAX_KINDS.items()}
_TEXT_ATTRIBUTES = frozenset({"msg", "filename", "text"})


class EntryCodegenError(ValueError):
    """A target code-generation error in the entry source."""


def _text(value: object) -> str | None:
    if value is None or isinstance(value, str):
        return value
    raise ValueError(f"unsupported SyntaxError text {value!r}")


def _number(value: object) -> int | None:
    if value is None or type(value) is int:
        return value
    raise ValueError(f"unsupported SyntaxError number {value!r}")


def _wire_syntax_diagnostic(info: ModuleSyntaxErrorInfo) -> ProgramSyntaxDiagnostic:
    """The parser's constructor arguments and overrides, as the stage holds them."""
    match info.args:
        case (str() as message,):
            location = None
        case (str() as message, tuple() as details) if len(details) in (4, 6):
            end = len(details) == 6
            location = ProgramSyntaxLocation(
                filename=_text(details[0]),
                lineno=_number(details[1]),
                offset=_number(details[2]),
                text=_text(details[3]),
                end=end,
                end_lineno=_number(details[4]) if end else None,
                end_offset=_number(details[5]) if end else None,
            )
        case _:
            raise ValueError(f"unsupported SyntaxError arguments: {info.args!r}")
    return ProgramSyntaxDiagnostic(
        kind=_SYNTAX_KINDS[info.exception_name],
        message=message,
        location=location,
        overrides=tuple(
            ProgramSyntaxOverride(
                attribute=attribute,
                text=_text(value) if attribute in _TEXT_ATTRIBUTES else None,
                number=None if attribute in _TEXT_ATTRIBUTES else _number(value),
            )
            for attribute, value in info.attribute_overrides
        ),
    )


def _syntax_error_info(diagnostic: ProgramSyntaxDiagnostic) -> ModuleSyntaxErrorInfo:
    """The exception a guest import of a refused source raises."""
    location = diagnostic.location
    args: tuple[object, ...]
    if location is None:
        args = (diagnostic.message,)
    else:
        details: tuple[object, ...] = (
            location.filename,
            location.lineno,
            location.offset,
            location.text,
        )
        if location.end:
            details += (location.end_lineno, location.end_offset)
        args = (diagnostic.message, details)
    return ModuleSyntaxErrorInfo(
        exception_name=_SYNTAX_NAMES[diagnostic.kind],
        args=args,
        attribute_overrides=tuple(
            (
                row.attribute,
                row.text if row.attribute in _TEXT_ATTRIBUTES else row.number,
            )
            for row in diagnostic.overrides
        ),
    )


def _refused_source_error(row: ProgramRefusedSource) -> ModuleSyntaxErrorInfo:
    refusal = row.codegen_refusal
    if row.diagnostic is not None and refusal is None:
        return _syntax_error_info(row.diagnostic)
    if refusal is None or row.diagnostic is not None:
        raise ValueError(
            "the compiler must provide one diagnostic for a refused source"
        )
    if refusal.kind == "docstring_encoding":
        args = refusal.encoding_error
        if args is None:
            raise ValueError(
                "the compiler omitted the docstring encoding error arguments"
            )
        return ModuleSyntaxErrorInfo(
            "UnicodeEncodeError",
            (
                args.encoding,
                "".join(map(chr, args.object)),
                args.start,
                args.end,
                args.reason,
            ),
            (),
        )
    if refusal.kind != "codegen_syntax" or refusal.encoding_error is not None:
        raise ValueError(f"unexpected code-generation refusal {refusal.kind!r}")
    path = Path(row.path)
    snapshot = _module_source.PythonSourceSnapshot.capture(path)
    if snapshot.sha256 != row.raw_digest:
        raise _module_source.PythonSourceChangedError(
            f"source changed during diagnosis: {path}"
        )
    filename = _module_resolution._toolchain_package_root().logical_source_path(path)
    lines = snapshot.text_for_filename(filename).split("\n")
    line = lines[refusal.lineno - 1]
    end_line = lines[refusal.end_lineno - 1]
    offset = len(line.encode()[: refusal.col_offset].decode()) + 1
    end_offset = len(end_line.encode()[: refusal.end_col_offset].decode()) + 1
    return ModuleSyntaxErrorInfo(
        "SyntaxError",
        (
            refusal.message,
            (
                filename,
                refusal.lineno,
                offset,
                line + "\n",
                refusal.end_lineno,
                end_offset,
            ),
        ),
        (),
    )


def discover_filesystem(
    target: TargetPythonVersion,
    entry: Path | tuple[str, ...],
    roots: list[tuple[ProgramRootKind, Path]],
) -> ProgramFilesystemResult | None:
    """Resolve an ordered provider probe or entry with explicit search roots."""
    from molt.cli.module_registry import RUNTIME_BUILTIN_MODULES
    from molt.cli.syntax_facts import default_syntax_facts_table

    # A release root grants access only to its indexed members. Putting it on
    # the ordinary search path would hide missing providers in the subject.
    search = tuple(i for i, (kind, _) in enumerate(roots) if kind != "upstream")
    upstream = None
    if len(search) != len(roots):
        lib = _upstream_lib(target)
        upstream = lib.declaration(roots.index(("upstream", lib.lib)))
    request = ProgramFilesystemInputs(
        cwd=str(entry.parent if isinstance(entry, Path) else Path.cwd()),
        selectors=(ProgramEntrySelector(kind="file", value=str(entry)),)
        if isinstance(entry, Path)
        else tuple(ProgramEntrySelector(kind="provider", value=name) for name in entry),
        roots=tuple(ProgramRoot(kind=kind, path=str(path)) for kind, path in roots),
        search=search,
        sdk_search=None,
        aliases=(),
        external_packages=(),
        stdlib_members=None,
        upstream_stdlib=upstream,
        explicit_roots=(),
        core_roots=(),
        spawn_root=None,
        providers=tuple(
            ProgramFixedProvider(
                name=name,
                kind="runtime_only",
                sha256=None,
                python_exports=(),
                runtime_imports=(),
            )
            for name in sorted(RUNTIME_BUILTIN_MODULES)
        ),
        normal_none_intrinsics=identity_words(0),
        canonical_imports=True,
        diagnostic_authority=_diagnostic_authority(target),
        machinery_roots=(),
        machinery_implementation=(),
        native_source_packages=(),
        native_support=(),
        assessments=(),
    )
    table = default_syntax_facts_table()
    result = table.discover_program(
        target, None, request, lambda row: _assess_source(row, target)
    )
    return result.filesystem


def _diagnostic_authority(target_python: TargetPythonVersion) -> tuple[int, ...]:
    return tuple(
        hashlib.sha256(f"cpython:{sys.version}:{target_python.short}".encode()).digest()
    )


def _assess_source(
    row: ProgramUndiagnosedSource, target_python: TargetPythonVersion
) -> ProgramSourceAssessment:
    """The driver's diagnostic for a source the compiler's parser rejected, or
    the text a codec the compiler lacks decodes (C1 debt: a Rust producer
    retires this)."""
    from molt.cli.frontend_pipeline import _syntax_error_info_from_exception

    path = Path(row.path)
    snapshot = _module_source.PythonSourceSnapshot.capture(path)
    if snapshot.sha256 != row.raw_digest:
        raise _module_source.PythonSourceChangedError(
            f"source changed during diagnosis: {row.path}"
        )
    # The diagnostic names the path the module's code reports (HF-372).
    filename = _module_resolution._toolchain_package_root().logical_source_path(path)
    try:
        text = snapshot.text_for_filename(filename)
        diagnose_rejected_source(text, filename=filename, target_python=target_python)
    except SyntaxError as exc:
        return ProgramSourceAssessment(
            path=row.path,
            raw_digest=row.raw_digest,
            diagnostic=_wire_syntax_diagnostic(_syntax_error_info_from_exception(exc)),
            decoded_text=None,
        )
    return ProgramSourceAssessment(
        path=row.path, raw_digest=row.raw_digest, diagnostic=None, decoded_text=text
    )


def _namespace_premise(
    row: ProgramNamespacePremise, normal_none_intrinsics: int
) -> PythonNamespacePremise:
    return PythonNamespacePremise(
        foreign_writes=None
        if row.foreign_writes is None
        else tuple(row.foreign_writes),
        foreign_writer=row.foreign_writer,
        member_writes=sum(w << (64 * i) for i, w in enumerate(row.member_writes)),
        entry_member_writes=sum(
            w << (64 * i) for i, w in enumerate(row.entry_member_writes)
        ),
        noncanonical_imports=tuple(row.noncanonical_imports),
        opaque_activation_sources=(
            None
            if row.opaque_activation_sources is None
            else tuple(map(source_key, row.opaque_activation_sources))
        ),
        namespace_reflected=row.namespace_reflected,
        exact_receivers=tuple(
            (source_key(pair.function), source_key(pair.owner))
            for pair in row.exact_receivers
        ),
        resolved_initializers=tuple(
            ResolvedInitializer(
                source_key(item.initializer),
                source_key(item.owner),
                tuple(map(source_key, item.sites)),
            )
            for item in row.resolved_initializers
        ),
        initializer_refusals=tuple(
            (source_key(row.owner), row.reason) for row in row.initializer_refusals
        ),
        code_rebinding=row.code_rebinding,
        escape_writes=tuple((w.name, w.writer) for w in row.escape_writes),
        instance_class_writer=row.instance_class_writer,
        frame_locals_writer=row.frame_locals_writer,
        cell_writer=row.cell_writer,
        normal_none_intrinsics=normal_none_intrinsics,
    )


def _bound(bound: StringBound) -> PythonStringBound:
    return PythonStringBound(bound.prefix, bound.suffix, bound.minimum)


def _writer(writer: ProgramImportWriter) -> ImportWriter:
    return ImportWriter(writer.site, writer.construct)


def _import_redirects(row: ProgramImportRedirects) -> ImportRedirects:
    return import_redirects(
        global_writers=map(_writer, row.global_writers),
        key_writers=((w.key, _writer(w.writer)) for w in row.key_writers),
        bound_writers=((_bound(w.bound), _writer(w.writer)) for w in row.bound_writers),
        guarded=(
            (
                g.name if g.bound is None else _bound(g.bound),
                _writer(g.writer),
                tuple(g.initialized),
            )
            for g in row.guarded
        ),
        spec_writers=((w.module, _writer(w.writer)) for w in row.spec_writers),
        spec_member_stores=map(_writer, row.spec_member_stores),
        escaped=None if row.escaped is None else row.escaped,
        import_hook_writers=map(_writer, row.import_hook_writers),
    )


def _parents(names: Collection[str], known: Collection[str]) -> frozenset[str]:
    """The known package parents an import of each name runs first."""
    return frozenset(
        parent
        for name in names
        for parent in module_prefixes(name)[:-1]
        if parent in known
    )


_ROLE_REASONS = {
    "explicit": ModuleReason.EXPLICIT_ROOT,
    "core": ModuleReason.CORE_REQUIRED,
    "native_runtime": ModuleReason.NATIVE_RUNTIME_PYTHON_IMPORT,
    "spawn": ModuleReason.SPAWN_ROOT,
    "import_machinery": ModuleReason.RUNTIME_IMPORT_ROOT,
}


@_source_tree_fingerprint_transaction()
def _prepare_import_plan(
    *,
    resolved_build_entry: _ResolvedBuildEntry,
    import_admission_policy: _ImportAdmissionPolicy,
    native_artifact_catalog: _NativeArtifactCatalog,
    stdlib_root: Path,
    target: Target,
    target_python: TargetPythonVersion,
    target_sys_platform: str | None,
    include_modules: Sequence[str],
    runtime_import_machinery: RuntimeImportMachinery,
    normal_none_intrinsics: int,
    syntax_facts: SyntaxFactsTable,
    module_reasons: dict[str, set[ModuleReason]],
) -> _ImportPlan:
    """Hold the program's filesystem revision and project its answer.

    Raises ``ValueError`` for a program the build refuses.
    """
    entry_module = resolved_build_entry.entry_module
    stdlib_allowlist = _module_stdlib_policy._stdlib_allowlist(target_python)
    inputs = _filesystem_inputs(
        resolved_build_entry=resolved_build_entry,
        import_admission_policy=import_admission_policy,
        native_artifact_catalog=native_artifact_catalog,
        stdlib_root=stdlib_root,
        target=target,
        target_python=target_python,
        stdlib_allowlist=stdlib_allowlist,
        include_modules=include_modules,
        runtime_import_machinery=runtime_import_machinery,
        normal_none_intrinsics=normal_none_intrinsics,
    )
    response = syntax_facts.discover_program(
        target_python,
        target_sys_platform,
        inputs,
        lambda row: _assess_source(row, target_python),
    )
    selection = response.filesystem
    assert selection is not None
    if selection.rejected_entry is not None:
        rejected = selection.rejected_entry
        info = _refused_source_error(rejected)
        error = _syntax_exception(info)
        if rejected.codegen_refusal is not None:
            from traceback import format_exception_only

            raise EntryCodegenError("".join(format_exception_only(error)).rstrip())
        filename = _module_resolution._toolchain_package_root().logical_source_path(
            Path(rejected.path)
        )
        raise ValueError(f"Syntax error in {filename}: {error}")
    if response.lowering is None or response.lowering.plan is None:
        raise ValueError("the compiler omitted the program's lowering plan")
    for lookup in selection.lookups:
        if lookup.kind == "absent":
            input_report.report_absent(lookup.path, exact=lookup.exact)
        elif lookup.kind == "unlisted":
            input_report.refuse(f"incomplete provider listing: {lookup.path}")
        else:
            observed = input_report.report_probe(lookup.path, exact=lookup.exact)
            expected = stat.S_IFREG if lookup.kind == "file" else stat.S_IFDIR
            if input_report.active() and (
                observed is None or not observed[0] or observed[1] != expected
            ):
                input_report.refuse(f"provider changed during the build: {lookup.path}")
    plan: ProgramLoweringPlan = response.lowering.plan
    if (
        len(selection.entries) != 1
        or (entry_slot := selection.entries[0].module) is None
        or selection.module_names[entry_slot] != entry_module
    ):
        raise ValueError(
            f"the compiler did not select the requested entry {entry_module!r}"
        )

    def physical(location: ProgramRootPath) -> Path:
        return Path(inputs.roots[location.root].path) / location.relative_path

    module_graph: dict[str, Path] = {}
    syntax_error_modules: dict[str, ModuleSyntaxErrorInfo] = {}
    source_hashes: dict[str, str] = {}
    source_packages: dict[str, bool] = {}
    namespace_portions: dict[str, tuple[str, ...]] = {}
    native: set[str] = set()
    premises: dict[str, PythonNamespacePremise] = {}
    for module, selected in zip(selection.module_names, selection.modules, strict=True):
        if selected.kind == "namespace":
            namespace_portions[module] = tuple(
                str(physical(part)) for part in selected.portions
            )
        elif selected.kind == "extension":
            native.add(module)
        else:
            if selected.location is None or selected.raw_sha256 is None:
                raise ValueError(f"missing source location or digest for {module}")
            path = physical(selected.location)
            module_graph[module] = path
            source_hashes[module] = bytes(selected.raw_sha256).hex()
            if selected.provider == "refused_source":
                syntax_error_modules[module] = _refused_source_error(
                    ProgramRefusedSource(
                        module=module,
                        path=str(path),
                        raw_digest=source_hashes[module],
                        diagnostic=selected.diagnostic,
                        codegen_refusal=selected.codegen_refusal,
                    )
                )
            elif selected.premise is None:
                raise ValueError(f"missing source premise for {module}")
            else:
                source_packages[module] = selected.kind == "package"
                premises[module] = _namespace_premise(
                    selected.premise, normal_none_intrinsics
                )
    if runtime_import_machinery is RuntimeImportMachinery.REGISTRY_ONLY and (
        namespace_portions
    ):
        raise ValueError(
            "the pure WASM profile has no Python import machinery to build the spec "
            "of namespace package(s) "
            + ", ".join(sorted(namespace_portions))
            + "; give each package an __init__.py or build with --wasm-profile auto"
        )
    reached_native = frozenset(native)
    source_modules = frozenset(module_graph)
    known_modules = source_modules | reached_native | frozenset(namespace_portions)
    rows = {row.name: row for row in plan.modules}
    roles = {row.role: frozenset(row.modules) for row in selection.support}
    # Dispatch roots (C2): every provider an import names, each support role's
    # roots and the native initializers, closed under known parents.
    requests = frozenset(
        name for row in plan.modules for name in row.dependencies
    ).union(*roles.values())
    # Each reached artifact, closed over capsule providers, and the custody
    # facts that hold only for what the program reaches.
    native_artifact_plan, native_errors = native_artifact_catalog.plan(
        known_modules | requests
    )
    if native_artifact_plan is None:
        raise ValueError(
            "External static package native-artifact custody errors: "
            + _external_native_artifact_error_summary(native_errors)
        )
    native_initializers = frozenset(
        spec.module for spec in native_artifact_plan.native_module_init_specs()
    )
    runtime_import_dispatch_roots = (
        (known_modules & requests)
        | _parents(requests, known_modules)
        | (source_modules & native_initializers)
        | _parents(native_initializers, source_modules)
    )
    # Diagnostics: each root's reason, and the closure reason on what it
    # reaches through the plan's dependencies.
    reached: dict[ModuleReason, set[str]] = {}
    for reason, roots in [
        (ModuleReason.ENTRY_ROOT, frozenset({entry_module})),
        *((_ROLE_REASONS[role], modules) for role, modules in roles.items()),
    ]:
        for name in roots:
            module_reasons.setdefault(name, set()).add(reason)
        seen = set(roots)
        work = list(roots)
        while work:
            row = rows.get(work.pop())
            for name in row.dependencies if row is not None else ():
                if name not in seen:
                    seen.add(name)
                    work.append(name)
                    module_reasons.setdefault(name, set()).add(reason.closure)
        reached[reason] = seen & source_modules
    parents = _parents(source_modules, source_modules) - frozenset().union(
        *reached.values()
    )
    for name in parents:
        module_reasons.setdefault(name, set()).add(ModuleReason.PACKAGE_PARENT)
    image_scope = resolved_build_entry.image_scope
    assert image_scope is not None
    image_scope = image_scope.with_root_modules(
        [entry_module, *(name for name in include_modules if name in module_graph)]
    )
    metadata = _build_module_graph_metadata(
        module_graph,
        stdlib_root=stdlib_root,
        upstream_root=_upstream_lib(target_python).lib,
        entry_module=entry_module,
        entry_execution_kind=image_scope.entry_execution_kind,
        namespace_portions_by_module=namespace_portions,
        namespace_premise_by_module=premises,
        demanded_callables_by_module={
            name: frozenset(map(source_key, row.demanded_callables))
            for name, row in rows.items()
        },
    )
    package_flags = dict(metadata.module_is_package_by_module)
    package_flags.update(source_packages)
    metadata = replace(
        metadata, module_is_package_by_module=MappingProxyType(package_flags)
    )
    return _ImportPlan(
        image_scope=image_scope,
        stdlib_allowlist=frozenset(stdlib_allowlist | {"molt", "molt.stdlib"}),
        module_graph=MappingProxyType(module_graph),
        source_sha256=MappingProxyType(source_hashes),
        syntax_error_modules=MappingProxyType(syntax_error_modules),
        lowering_plan=plan,
        runtime_import_dispatch_roots=runtime_import_dispatch_roots,
        spawn_enabled=bool(roles.get("spawn")),
        namespace_portions_by_module=MappingProxyType(namespace_portions),
        known_modules=known_modules,
        direct_call_modules=source_modules,
        declared_root_modules=frozenset(image_scope.root_modules) & source_modules,
        entry_reachable_modules=frozenset(reached[ModuleReason.ENTRY_ROOT]),
        runtime_support_modules=frozenset(
            name
            for reason in (
                ModuleReason.RUNTIME_IMPORT_ROOT,
                ModuleReason.SPAWN_ROOT,
            )
            for name in reached.get(reason, ())
        ),
        stdlib_support_modules=frozenset(reached.get(ModuleReason.CORE_REQUIRED, ())),
        package_parent_modules=parents,
        module_graph_metadata=metadata,
        native_artifact_plan=native_artifact_plan,
        import_redirects=_import_redirects(selection.import_redirects),
        native_support_function_roots_by_module=MappingProxyType(
            {
                name: tuple(row.source.support_roots)
                for name, row in rows.items()
                if row.source.support_roots
            }
        ),
    )


def _syntax_exception(info: ModuleSyntaxErrorInfo) -> SyntaxError | UnicodeEncodeError:
    if info.exception_name == "UnicodeEncodeError":
        # The wire producer issued the builtin's exact constructor arguments.
        encoding, text, start, end, reason = info.args
        assert isinstance(encoding, str) and isinstance(text, str)
        assert (
            isinstance(start, int) and isinstance(end, int) and isinstance(reason, str)
        )
        return UnicodeEncodeError(encoding, text, start, end, reason)
    error_type = {
        "SyntaxError": SyntaxError,
        "IndentationError": IndentationError,
        "TabError": TabError,
    }[info.exception_name]
    error = error_type(*info.args)
    for attribute, value in info.attribute_overrides:
        setattr(error, attribute, value)
    return error

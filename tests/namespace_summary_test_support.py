"""Raw namespace summaries for tests, from the Rust producer (HF-938 Q1).

The summary of a source is a syntax fact of its text: tests ask the default
syntax facts table for it, exactly as a build asks its own table. A scan or a
binding analysis under a closed namespace premise reads the module's own
writes from a seeded AST admission or from its policy; these helpers supply
both.
"""

from __future__ import annotations

import ast
from pathlib import Path
from molt.backend_protocol_generated import ProgramFilesystemResult, ProgramRootKind
from dataclasses import replace
from molt.cli.syntax_facts import default_syntax_facts_table
from molt.compiler_analysis.python_binding_facts import PythonBindingIndex
from molt.compiler_analysis.python_binding_flow import (
    PythonBindingFlowPolicy,
    PythonBindingPolicy,
    analyze_python_source_bindings,
)
from molt.compiler_analysis.python_imports import (
    ImportScanMode,
    _ImportDiscoveryProjection,
)
from molt.compiler_analysis.python_namespace_graph import PythonNamespacePremise
from molt.compiler_analysis.python_namespace_writes import (
    PythonNamespaceSummary,
    PythonOwnNamespaceWrites,
    python_package_name,
)
from molt.compiler_analysis.python_source_keys import (
    PythonSourceKey,
    _PythonAstDigestAdmission,
)
from molt.compiler_analysis.python_string_facts import SourceStringArguments
from molt.target_python import (
    _DEFAULT_TARGET_PYTHON_VERSION,
    _SUPPORTED_TARGET_PYTHON_BY_SHORT,
    TargetPythonVersion,
)


def _target(
    target_python: tuple[int, int] | TargetPythonVersion,
) -> TargetPythonVersion:
    if isinstance(target_python, TargetPythonVersion):
        return target_python
    major, minor = target_python
    return _SUPPORTED_TARGET_PYTHON_BY_SHORT[f"{major}.{minor}"]


def rust_namespace_summary(
    source: str,
    *,
    package: str | None = None,
    target_python: tuple[int, int]
    | TargetPythonVersion = _DEFAULT_TARGET_PYTHON_VERSION,
    support_roots: tuple[str, ...] = (),
) -> PythonNamespaceSummary:
    """The source's raw summary under ``package`` (None: no relative imports)."""
    summary = default_syntax_facts_table().namespace_summary(
        source,
        _target(target_python),
        package=package,
        support_roots=support_roots,
    )
    assert summary is not None, "the target minor's parser refuses the source"
    return summary


def rust_own_namespace_writes(
    source: str,
    *,
    target_python: tuple[int, int]
    | TargetPythonVersion = _DEFAULT_TARGET_PYTHON_VERSION,
) -> PythonOwnNamespaceWrites:
    """The source's own namespace writes (they do not depend on the package)."""
    return PythonOwnNamespaceWrites.of(
        rust_namespace_summary(source, target_python=target_python)
    )


def seeded_admission(
    source: str,
    tree: ast.Module,
    *,
    module_name: str | None = None,
    is_package: bool = False,
    target_python: tuple[int, int]
    | TargetPythonVersion = _DEFAULT_TARGET_PYTHON_VERSION,
    support_roots: tuple[str, ...] = (),
) -> _PythonAstDigestAdmission:
    """An AST admission of ``tree`` (parsed from ``source``) seeded with its
    summary, as a build's scan seeds it."""
    admission = _PythonAstDigestAdmission(tree)
    default_syntax_facts_table().seed_namespace_summary(
        admission,
        source,
        _target(target_python),
        package=python_package_name(module_name or "", is_package=is_package),
        support_roots=support_roots,
    )
    return admission


def with_own_namespace_writes[P: PythonBindingFlowPolicy](source: str, policy: P) -> P:
    """``policy`` carrying the source's own writes when it closes the
    foreign write set and does not carry them yet."""
    if (
        policy.foreign_namespace_writes is None
        or policy.own_namespace_writes is not None
    ):
        return policy
    return replace(
        policy,
        own_namespace_writes=rust_own_namespace_writes(
            source, target_python=policy.target_python
        ),
    )


def analyze_source_bindings(
    source: str,
    *,
    filename: str = "<unknown>",
    policy: PythonBindingPolicy = PythonBindingPolicy(),
) -> PythonBindingIndex:
    """``analyze_python_source_bindings`` with the source's own writes."""
    return analyze_python_source_bindings(
        source, filename=filename, policy=with_own_namespace_writes(source, policy)
    )


def collect_imports_for_graph_from_source(
    source: str,
    module_name: str | None = None,
    is_package: bool = False,
    *,
    import_scan_mode: ImportScanMode = "full",
    namespace_premise: PythonNamespacePremise | None = None,
    source_owner: PythonSourceKey | None = None,
    source_arguments: SourceStringArguments = (),
    target_python: TargetPythonVersion = _DEFAULT_TARGET_PYTHON_VERSION,
) -> _ImportDiscoveryProjection:
    """``_collect_imports_for_graph`` over ``source`` parsed and seeded as a
    build's scan admits it."""
    from molt.compiler_analysis.python_import_scan import _collect_imports_for_graph

    tree = ast.parse(source)
    return _collect_imports_for_graph(
        tree,
        module_name,
        is_package,
        import_scan_mode=import_scan_mode,
        namespace_premise=namespace_premise,
        source_owner=source_owner,
        source_arguments=source_arguments,
        target_python=target_python,
        ast_digest_admission=seeded_admission(
            source,
            tree,
            module_name=module_name,
            is_package=is_package,
            target_python=target_python,
        ),
    )


def discover_filesystem(
    target: TargetPythonVersion,
    entry: Path | tuple[str, ...],
    roots: list[tuple[ProgramRootKind, Path]],
) -> ProgramFilesystemResult | None:
    from molt.backend_protocol_generated import (
        ProgramEntrySelector,
        ProgramFilesystemInputs,
        ProgramFixedProvider,
        ProgramRoot,
    )
    from molt.cli.module_registry import RUNTIME_BUILTIN_MODULES
    from molt.cli.module_graph import (
        _assess_source,
        _diagnostic_authority,
        _upstream_lib,
    )
    from molt.cli.owner_scans import identity_words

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

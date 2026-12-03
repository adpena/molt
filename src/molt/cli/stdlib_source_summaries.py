"""Release-built source identities and stdlib initializer requests.

The raw namespace summaries the initializer scans read come from the Rust
producer's syntax facts (HF-938 Q1); the archive never stores them.
"""

from __future__ import annotations

import ast
from collections.abc import Mapping
from dataclasses import dataclass
from functools import cached_property
import io
from pathlib import Path
import re
import sys
from typing import Literal, TypedDict
from zipfile import ZIP_DEFLATED, BadZipFile, ZipFile, ZipInfo

from molt.cli.cache_fingerprints import (
    _import_scan_tooling_fingerprint,
    _source_tree_fingerprint_transaction,
)
from molt.cli.json_cache import SOURCE_ANALYSIS_CACHE_MAX_BYTES
from molt.cli.module_graph_cache import (
    _import_scan_payload,
    _import_scan_cache_key,
)
from molt.cli.module_source import PythonSourceSnapshot
from molt.compiler_analysis.python_import_scan import SourceImportPurpose
from molt.compiler_analysis.python_imports import UnresolvedStaticImportError
from molt.cli.syntax_facts import (
    SyntaxFactsTable,
    default_syntax_facts_table,
    operation_syntax_facts_table,
)
from molt.compiler_analysis.python_namespace_graph import PythonNamespacePremise
from molt.compiler_analysis.python_source_keys import (
    PythonAstLineIdentity,
    _PythonAstDigestAdmission,
    python_ast_line_identity,
)
from molt.compiler_distribution import InstalledCompiler, installed_compiler
from molt.exact_json import canonical_json_bytes, encode_frontend_payload, loads_exact
from molt.source_root import compiler_source_root, installed_distribution_root
from molt.target_python import (
    TargetPythonVersion,
    _parse_source_for_target,
    _SUPPORTED_TARGET_PYTHON_VERSIONS,
)

_SCHEMA = "molt.stdlib-namespace-syntax.v4"
NAMESPACE_SYNTAX_MEMBER = "namespace-syntax.json"
_INITIALIZERS = "initializers/"
_INITIALIZER_MEMBER = re.compile(r"initializers/[0-9a-f]{24}")
_SHA256 = re.compile(r"[0-9a-f]{64}")
_TARGET_TAGS = frozenset(target.tag for target in _SUPPORTED_TARGET_PYTHON_VERSIONS)
type _Key = tuple[str, str, str]


class _InitializerContext(TypedDict):
    module_name: str
    is_package: bool
    import_scan_mode: Literal["module_init"]
    purpose: SourceImportPurpose
    target_python: TargetPythonVersion


def _write_initializers(
    archive: ZipFile,
    captured: PythonSourceSnapshot,
    admission: _PythonAstDigestAdmission,
    tree: ast.Module,
    *,
    context: _InitializerContext,
    premise: PythonNamespacePremise,
) -> None:
    from molt.cli.module_graph_discovery import _collect_module_import_scan
    from molt.cli.module_resolution import _ModuleResolutionCache

    # Native for this bundle coordinate, WASI, and source targets without an OS.
    for platform in (sys.platform, "wasi", None):
        try:
            _, requests = _collect_module_import_scan(
                captured.path,
                tree,
                **context,
                source_owner=None,
                source_arguments=(),
                runtime_import_custody=None,
                ast_digest_admission=admission,
                namespace_premise=premise,
                resolution_cache=_ModuleResolutionCache(target_sys_platform=platform),
            )
        except UnresolvedStaticImportError:
            # A refusal is evaluated in the importing program's actual context.
            continue
        payload = encode_frontend_payload(
            _import_scan_payload(
                **context,
                scan=requests,
                source_sha256=captured.sha256,
                source_size=len(captured.content),
                target_sys_platform=platform,
            )
        )
        if len(payload) > SOURCE_ANALYSIS_CACHE_MAX_BYTES:
            continue
        key = _import_scan_cache_key(
            captured.path,
            **context,
            namespace_premise=premise,
            snapshot=captured,
            target_sys_platform=platform,
        )
        archive.writestr(
            ZipInfo(_INITIALIZERS + key), payload, compress_type=ZIP_DEFLATED
        )


@_source_tree_fingerprint_transaction()
def encode_stdlib_source_summaries(
    source_roots: Mapping[TargetPythonVersion, Path],
    *,
    syntax_facts: SyntaxFactsTable | None = None,
) -> bytes:
    """Produce source scan records for each target's selected library root."""
    from molt.cli.module_resolution import _module_name_from_relative_parts
    from molt.cli.python_import_resolution import python_package_child_names
    from molt.cli.python_import_topology import PythonImportTopology

    records: dict[_Key, int] = {}
    line_identities: dict[PythonAstLineIdentity, int] = {}
    archive_bytes = io.BytesIO()
    topology = PythonImportTopology()
    if not source_roots or not source_roots.keys() <= set(
        _SUPPORTED_TARGET_PYTHON_VERSIONS
    ):
        raise ValueError("stdlib summary roots must name supported CPython targets")
    targets_by_root: dict[Path, list[TargetPythonVersion]] = {}
    for target in _SUPPORTED_TARGET_PYTHON_VERSIONS:
        if target in source_roots:
            targets_by_root.setdefault(source_roots[target], []).append(target)
    inputs: list[
        tuple[PythonSourceSnapshot, tuple[str, ...], list[TargetPythonVersion]]
    ] = []
    for root, targets in targets_by_root.items():
        paths = sorted(root.rglob("*.py"))
        if not paths:
            raise ValueError(f"stdlib summary root has no Python sources: {root}")
        inputs.extend(
            (PythonSourceSnapshot.capture(path), path.relative_to(root).parts, targets)
            for path in paths
        )
    syntax_facts = (
        default_syntax_facts_table()
        if syntax_facts is None
        else operation_syntax_facts_table(syntax_facts)
    )
    for captured, relative, targets in inputs:
        package = ".".join(relative[:-1])
        for target in targets:
            syntax_facts.expect(
                captured.text,
                target,
                captured.path,
                utf8_file=captured.utf8_file,
                package=package,
            )
    syntax_facts.flush()
    with ZipFile(archive_bytes, "w") as archive:
        for captured, relative, targets in inputs:
            path = captured.path
            package = ".".join(relative[:-1])
            module = _module_name_from_relative_parts(relative, fallback_parent="")
            is_package = path.name == "__init__.py"
            children = (
                tuple(
                    sorted(
                        python_package_child_names(
                            (path.parent,), import_topology=topology
                        )
                    )
                )
                if is_package
                else ()
            )
            for target in targets:
                premise = PythonNamespacePremise(children, 0, 0, (), ()).scan_view(
                    syntax_facts.universe(
                        captured.text,
                        target,
                        captured.path,
                        utf8_file=captured.utf8_file,
                    )
                )
                try:
                    tree = _parse_source_for_target(
                        captured.text, filename=str(path), target_python=target
                    )
                except SyntaxError:
                    continue
                # Syntax admission canonicalizes the shared tree in place.
                # Relocation proves the parsed source before those rewrites.
                parsed_identity = python_ast_line_identity(tree)
                identity_id = line_identities.setdefault(
                    parsed_identity, len(line_identities)
                )
                records[target.tag, captured.sha256, package] = identity_id
                if module:
                    admission = _PythonAstDigestAdmission(tree)
                    syntax_facts.seed_namespace_summary(
                        admission,
                        captured.text,
                        target,
                        captured.path,
                        utf8_file=captured.utf8_file,
                        package=package,
                    )
                    context = _InitializerContext(
                        module_name=module,
                        is_package=is_package,
                        import_scan_mode="module_init",
                        purpose=SourceImportPurpose.EXECUTION,
                        target_python=target,
                    )
                    _write_initializers(
                        archive,
                        captured,
                        admission,
                        tree,
                        context=context,
                        premise=premise,
                    )
        document = {
            "schema": _SCHEMA,
            "producer": _import_scan_tooling_fingerprint(),
            "parser": sys.version,
            "lines": [identity.record() for identity in line_identities],
            "rows": [[*key, record] for key, record in sorted(records.items())],
        }
        archive.writestr(
            ZipInfo(NAMESPACE_SYNTAX_MEMBER),
            canonical_json_bytes(document),
            compress_type=ZIP_DEFLATED,
        )
    return archive_bytes.getvalue()


@dataclass(frozen=True, slots=True)
class _SourceSyntax:
    line_identity: PythonAstLineIdentity


@dataclass(frozen=True, slots=True)
class _NamespaceSyntax:
    parser: str
    records: dict[_Key, _SourceSyntax]


class InstalledStdlibSourceSummaries:
    """Admit one manifest-bound archive per source-resolution operation."""

    def __init__(self, compiler: InstalledCompiler) -> None:
        raw = compiler.capture_stdlib_source_summaries()
        try:
            self.archive = ZipFile(io.BytesIO(raw))
            names = self.archive.namelist()
            if (
                NAMESPACE_SYNTAX_MEMBER not in names
                or len(set(names)) != len(names)
                or any(
                    name != NAMESPACE_SYNTAX_MEMBER
                    and _INITIALIZER_MEMBER.fullmatch(name) is None
                    for name in names
                )
            ):
                raise ValueError("Invalid installed stdlib summary archive members")
        except BadZipFile as exc:
            raise ValueError("Invalid installed stdlib summary archive") from exc

    @cached_property
    def _syntax(self) -> _NamespaceSyntax:
        document = loads_exact(self._read(NAMESPACE_SYNTAX_MEMBER).decode("utf-8"))
        if (
            not isinstance(document, dict)
            or set(document) != {"schema", "producer", "parser", "lines", "rows"}
            or document["schema"] != _SCHEMA
            or document["producer"] != _import_scan_tooling_fingerprint()
            or not isinstance(document["parser"], str)
            or not document["parser"]
            or not isinstance(document["lines"], list)
            or not isinstance(document["rows"], list)
        ):
            raise ValueError(
                "Invalid installed stdlib namespace syntax schema or producer"
            )
        identities = tuple(PythonAstLineIdentity.read_records(document["lines"]))
        referenced: set[int] = set()
        records: dict[_Key, _SourceSyntax] = {}
        previous: _Key | None = None
        for row in document["rows"]:
            if not isinstance(row, list) or len(row) != 4:
                raise ValueError("Invalid installed stdlib namespace syntax row")
            target, source, package, identity_id = row
            if (
                not isinstance(target, str)
                or target not in _TARGET_TAGS
                or not isinstance(source, str)
                or _SHA256.fullmatch(source) is None
                or not isinstance(package, str)
                or type(identity_id) is not int
                or not 0 <= identity_id < len(identities)
                or identities[identity_id] is None
            ):
                raise ValueError("Invalid installed stdlib namespace syntax identity")
            key = (target, source, package)
            if previous is not None and key <= previous:
                raise ValueError("Installed stdlib namespace syntax rows are unordered")
            previous = key
            line_identity = identities[identity_id]
            assert line_identity is not None
            records[key] = _SourceSyntax(line_identity)
            referenced.add(identity_id)
        if len(referenced) != len(identities):
            raise ValueError("Installed stdlib syntax has unreferenced line identities")
        return _NamespaceSyntax(document["parser"], records)

    @classmethod
    def selected(cls) -> InstalledStdlibSourceSummaries | None:
        source_root = compiler_source_root()
        if installed_distribution_root(source_root) is None:
            return None
        compiler = installed_compiler(source_root)
        assert compiler is not None
        return cls(compiler)

    def _read(self, name: str) -> bytes:
        member = self.archive.getinfo(name)
        if not 0 < member.file_size <= SOURCE_ANALYSIS_CACHE_MAX_BYTES:
            raise ValueError("Installed stdlib summary member exceeds its byte policy")
        with self.archive.open(member) as stream:
            payload = stream.read(member.file_size + 1)
        if len(payload) != member.file_size:
            raise ValueError("Installed stdlib summary member has the wrong size")
        return payload

    def initializer(self, key: str) -> bytes | None:
        try:
            return self._read(_INITIALIZERS + key)
        except KeyError:
            return None

    def line_identity(
        self,
        snapshot: PythonSourceSnapshot,
        *,
        package: str,
        target: TargetPythonVersion,
    ) -> PythonAstLineIdentity | None:
        """Reuse a source's parser-bound identity before any user-side parse."""
        syntax = self._syntax
        if syntax.parser != sys.version:
            return None
        row = syntax.records.get((target.tag, snapshot.sha256, package))
        return None if row is None else row.line_identity
